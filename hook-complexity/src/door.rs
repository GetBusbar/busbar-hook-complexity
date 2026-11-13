// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::routing::{self, Classifier};
use crate::{config::Config, ALIAS, NAME};
use busbar_contract::abi::hook::{Tail, CLASS_GATE, PROMPT_RO, USER_NO};
use busbar_contract::abi::mechanism::door::{MarkWord, Rewrite, Statement, MARK_WORD_HOOK};
use busbar_contract::abi::mechanism::ticket::CompletionHandle;
use busbar_contract::abi::sdk::door::{abi_str, alias, statement};
use busbar_contract::abi::sdk::exchange::Op;
use busbar_contract::abi::sdk::hook::{
    statement_with_tail, tail, ConfigureCheckpoint, Decoded, Hook, HookOpen, Verdict,
};
use busbar_contract::plugin::markers::HookKind;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::task::Poll;
const TAIL: &Tail = &tail(CLASS_GATE, PROMPT_RO, USER_NO);
const MARKS: &[MarkWord] = &[MarkWord {
    class: MARK_WORD_HOOK,
    _reserved: 0,
    word: abi_str(ALIAS),
}];
const REWRITES: &[Rewrite] = &[alias(ALIAS)];
busbar_contract::statement_extensions!(EXTENSIONS:[(busbar_contract::abi::mechanism::extensions::EXT_DECLARES,include_bytes!("../declares.json")),]);
const STATEMENT: Statement = Statement {
    settings_schema: busbar_contract::abi::mechanism::call::Blob::json(include_bytes!(
        "../settings.schema.json"
    )),
    extensions: EXTENSIONS,
    rewrites: REWRITES.as_ptr(),
    rewrites_len: REWRITES.len(),
    mark_words: MARKS.as_ptr(),
    mark_words_len: MARKS.len(),
    ..statement_with_tail(statement(NAME, env!("CARGO_PKG_VERSION"), 64), TAIL)
};
struct Complexity {
    classifier: Classifier,
    checkpoint: Mutex<(u64, u64)>,
}
struct Invocation {
    /// The child request, kept until the child answers (the same bytes on every poll).
    payload: Result<Vec<u8>, &'static str>,
    /// The chosen tier's index once the child answered.
    answer: Option<Result<usize, &'static str>>,
}
/// The child's answer is read into this, at most this long.
const CHILD_OUT_BYTES: usize = 65_536;
std::thread_local! {
    /// One child output buffer per thread, reused by every poll on it: the answer is read and
    /// classified within the call, and no buffer is lent past it.
    static CHILD_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
/// Runs `f` over a zeroed `CHILD_OUT_BYTES` buffer: the thread's own, or (re-entered, or the thread
/// exiting) a fresh one. `f` reports how much of the buffer the host wrote, which is zeroed again
/// before the buffer returns to the thread.
fn with_child_out<R>(f: impl FnOnce(&mut [u8]) -> (R, usize)) -> R {
    let mut f = Some(f);
    let reused = CHILD_OUT.try_with(|cell| {
        let mut out = cell.try_borrow_mut().ok()?;
        if out.len() != CHILD_OUT_BYTES {
            *out = vec![0; CHILD_OUT_BYTES];
        }
        let (result, written) = (f.take()?)(&mut out);
        out[..written.min(CHILD_OUT_BYTES)].fill(0);
        Some(result)
    });
    match (reused, f) {
        (Ok(Some(result)), _) => result,
        (_, Some(f)) => f(&mut vec![0; CHILD_OUT_BYTES]).0,
        // `f` ran on the thread's buffer but its result was lost: unreachable, as `f` is taken
        // only after the buffer is borrowed and its result is always returned.
        (_, None) => unreachable!("child output closure consumed without a result"),
    }
}
fn abstain(reason: &'static str) -> Poll<Verdict> {
    tracing::debug!(reason, "complexity abstained");
    Poll::Ready(Verdict::Abstain)
}
impl Hook for Complexity {
    fn decide(&self, view: &Decoded<'_>, op: &Op<'_, HookKind>) -> Poll<Verdict> {
        let Ok(invocation) = op.context(|| {
            Arc::new(Mutex::new(Invocation {
                payload: routing::payload(view, &self.classifier),
                answer: None,
            }))
        }) else {
            return abstain("invocation_context_unavailable");
        };
        let mut invocation = invocation.lock().unwrap_or_else(|e| e.into_inner());
        if invocation.answer.is_none() {
            let bytes = match &invocation.payload {
                Ok(bytes) => bytes,
                Err(reason) => return abstain(reason),
            };
            let Some(services) = op.host().and_then(|host| host.services()) else {
                return abstain("child_service_unavailable");
            };
            // Same ticket, sequence and owned payload on every poll. Host memoization also
            // survives subsequent routing/failover invocations of this hook.
            let handle = CompletionHandle {
                ticket: op.ticket(),
                seq: 0,
                _reserved: 0,
            };
            let result =
                with_child_out(|output| match services.hook_child(handle, bytes, output) {
                    Poll::Pending => (None, 0),
                    Poll::Ready(Ok((200, bytes))) => (
                        Some(routing::classify(bytes, &self.classifier)),
                        bytes.len(),
                    ),
                    Poll::Ready(Ok((_, bytes))) => {
                        (Some(Err("classifier_unavailable")), bytes.len())
                    }
                    Poll::Ready(Err(_)) => {
                        (Some(Err("child_refused_or_timed_out")), CHILD_OUT_BYTES)
                    }
                });
            let Some(result) = result else {
                return Poll::Pending;
            };
            invocation.answer = Some(result);
            // Answered: the request bytes are never sent again.
            invocation.payload = Ok(Vec::new());
        }
        match invocation.answer.expect("completed child") {
            Ok(tier) => Poll::Ready(routing::verdict(tier, view, &self.classifier.config)),
            Err(reason) => abstain(reason),
        }
    }
    fn configure(
        &self,
        settings: &serde_json::Map<String, serde_json::Value>,
        version: u64,
    ) -> Result<(), String> {
        self.checkpoint(settings, version).map(|_| ())
    }
    fn configure_checkpoint(
        &self,
        settings: &serde_json::Map<String, serde_json::Value>,
        version: u64,
    ) -> Result<Option<ConfigureCheckpoint>, String> {
        self.checkpoint(settings, version).map(Some)
    }
}
impl Complexity {
    fn checkpoint(
        &self,
        settings: &serde_json::Map<String, serde_json::Value>,
        version: u64,
    ) -> Result<ConfigureCheckpoint, String> {
        // The map encodes exactly as the object value it is, without cloning it into one.
        let settings = serde_json::to_string(settings).map_err(|e| e.to_string())?;
        let proposed = Config::parse(&settings)?;
        let config = &self.classifier.config;
        if proposed != *config {
            return Err(
                "complexity settings are immutable per instance; reload the hook configuration"
                    .into(),
            );
        }
        let bytes = serde_json::to_vec(config).map_err(|e| e.to_string())?;
        let mut current = self.checkpoint.lock().unwrap_or_else(|e| e.into_inner());
        let (revision, applied_version) = if version < current.1 {
            *current
        } else {
            (
                current
                    .0
                    .checked_add(1)
                    .ok_or("configuration revision exhausted")?,
                version,
            )
        };
        let checkpoint = ConfigureCheckpoint::new(revision, applied_version, bytes)?;
        *current = (revision, applied_version);
        Ok(checkpoint)
    }
}
/// Opens a hook with an immutable classification configuration.
pub struct Open;
impl HookOpen for Open {
    fn open(settings: &str) -> Result<Box<dyn Hook>, String> {
        Ok(Box::new(Complexity {
            classifier: Classifier::new(Config::parse(settings)?)?,
            checkpoint: Mutex::new((0, 0)),
        }))
    }
}
busbar_contract::hook_door! {open:Open,statement:STATEMENT,}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classification_child_buffer_is_reused_zeroed_and_never_shared_when_reentered() {
        let first = with_child_out(|out| {
            assert_eq!(out.len(), CHILD_OUT_BYTES);
            assert!(out.iter().all(|b| *b == 0));
            out[..5].copy_from_slice(b"hello");
            // Re-entered while the thread's buffer is lent: a fresh zeroed buffer, not the same.
            let inner = with_child_out(|inner| {
                assert_eq!(inner.len(), CHILD_OUT_BYTES);
                assert!(inner.iter().all(|b| *b == 0));
                (inner.as_ptr() as usize, 0)
            });
            assert_ne!(inner, out.as_ptr() as usize);
            (out.as_ptr() as usize, 5)
        });
        let second = with_child_out(|out| {
            assert!(
                out.iter().all(|b| *b == 0),
                "written bytes are zeroed again"
            );
            (out.as_ptr() as usize, 0)
        });
        assert_eq!(first, second, "the thread's buffer is reused");
    }
}

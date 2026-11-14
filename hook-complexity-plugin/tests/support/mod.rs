// SPDX-License-Identifier: Apache-2.0
//! No general host services are granted to the classifier fixture. Child authority is separate.
use busbar_contract::services::*;
pub struct NoGeneralServices;
impl HostServices for NoGeneralServices {
    fn now(&self) -> Reading {
        panic!("classification hook called an ungranted host service")
    }
    fn dest_judge(&self, _: &str, _: u32, _: u32, _: Option<Later>) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn records_get(&self, _: &Caller, _: &str, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn records_list(&self, _: &Caller, _: RecordsList, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn records_claim(&self, _: &Caller, _: &str, _: &[u8], _: u64, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn sign(&self, _: &Caller, _: &[u8]) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_sight(&self, _: &Caller, _: &str, _: &str, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_unreached(&self, _: &Caller, _: &str) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_sight_item(&self, _: &Caller, _: &str, _: &str, _: &str, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_decide(
        &self,
        _: &Caller,
        _ticket: busbar_contract::abi::mechanism::ticket::Ticket,
        _: TrustKeyRef<'_>,
        _: Option<&str>,
        _: bool,
        _: Later,
    ) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_state(&self, _: &Caller, _: &str) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_serves(&self, _: &Caller, _: &str, _: Option<&str>, _: Option<&str>) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_due(&self, _: &Caller) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn trust_verify(&self, _: &Caller, _: &str, _: &[u8], _: &[u8]) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn entitlement_check(&self, _: &Caller, _: Option<u64>, _: &str) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn session_emit(&self, _: &Caller, _: u64, _: &[u8]) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn ticket_mint(&self, _: &Caller, _: Option<u64>, _: u64, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn ticket_take(&self, _: &Caller, _: Option<u64>) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn random_fill(&self, _: u64) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn records_secret(&self, _: &str, _: &str, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn unit_nest(&self, _: &Caller, _: Option<u64>, _: NestAsk, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn work_open(&self, _: &Caller, _: Option<u64>, _: &str, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn work_find(&self, _: &Caller, _: Option<u64>, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn work_settle(&self, _: &Caller, _: Option<u64>, _: u64, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn work_resume(&self, _: &Caller, _: Option<u64>, _: u64, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn disk_append(&self, _: &DiskDest, _: Vec<u8>, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn verify_lookup(&self, _: &Caller, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn verify_store(&self, _: &Caller, _: &[u8], _: &[u8], _: u64) -> Stored {
        panic!("classification hook called an ungranted host service")
    }
    fn content_scan(&self, _: &Caller, _: Option<u64>, _: &[u8], _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn hook_call(&self, _: &Caller, _: Option<u64>, _: HookAsk, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
    fn snapshot_read(&self, _: &Caller, _: u32, _: Later) -> Ran {
        panic!("classification hook called an ungranted host service")
    }
}

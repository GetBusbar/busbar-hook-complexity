# busbar-hook-complexity

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Busbar](https://img.shields.io/badge/busbar-1.6.0-0A66C2)](https://getbusbar.com)
[![Plugin kind](https://img.shields.io/badge/kind-hook-2ea043)](https://github.com/GetBusbar/busbar/blob/main/docs/plugins.md)

`busbar-hook-complexity` is a `kind: hook` routing plugin (canonical name `busbar-hook-complexity`, config alias and strategy word `complexity`). It sends the windowed `user`/`assistant` messages from the completed request text to a classifier route through one bounded, host-admitted child request, then gives priority to the candidates of the tier the classifier picks. It is **linked into the default Busbar 1.6.0 distribution** and can also be packaged as a signed plugin tarball for core-only builds.

| kind | alias | crates | busbar | license |
|---|---|---|---|---|
| `hook` | `complexity` | `busbar-hook-complexity` (rlib), `busbar-hook-complexity-plugin` (cdylib) | 1.6.0 | Apache-2.0 |

## Installation & enabling

The default `busbar` 1.6.0 binary links this hook, so a default build needs no `plugins.enabled: true`. Declare a `hooks:` instance with `module: complexity` and attach it to a pool (see [Configuration](#configuration)).

For minimal or core-only builds, the same hook ships as the `busbar-hook-complexity-plugin` cdylib. Build it in release with the `dropped-in` feature, which exports the single `busbar_plugin` symbol. The build output is a bare shared library, which the loader does not accept on its own. Package it with `busbar-plugin-pack pack --kind hook` (declaring `--needs-prompt ro` for the prompt grant). This produces a `.tar.gz` containing the library and a signed `manifest.json` that binds the library's SHA-256. Then set `plugins.enabled: true` (it defaults to `false`, and while it is off nothing in the directory loads) and drop the tarball into `plugins.dir`. A first-party tarball also carries a release seal. The production binary embeds two ECDSA P-256 root keys that verify the seal's keys document, which authorizes the signer of the release manifest that binds the plugin. `busbar --list-plugins` reads only the manifests and never loads plugin code. It reports each tarball's signature and trust status (for example `first-party`, `unsigned`, `tampered` or `INVALID`), but it can still exit successfully when an artifact is invalid or untrusted, so read the per-row status rather than the exit code. Booting with plugins enabled verifies the tarball and aborts on any invalid artifact. See [plugins](https://github.com/GetBusbar/busbar/blob/main/docs/plugins.md) and [verify](https://github.com/GetBusbar/busbar/blob/main/docs/verify.md).

## How it works

The hook serves `POINT_ROUTE` through `on_io` and claims the strategy word `complexity` (`D_WORD`). For each routed request it:

1. Reads the routing view: the optional `tool_count` and `has_tools` fields, the required `request_text_complete` field (all `P_FIELD`, decimal text), the content type (`S_CONTENT_TYPE`), the content document (`CONTENT`) and each candidate's member record (`C_MEMBER`).
2. Builds a classification request from the latest `user` message and up to `previous_messages` messages before it, bounded by `max_input_bytes`.
3. Checks that at least one candidate matches a configured tier and that at least two candidates differ in tier membership, so it does not send a classifier request that could never change the order.
4. Asks the classifier once through core's CHILD step.
5. Validates the answer and returns `VERDICT` prioritize with an `ORDER` of the matching candidates, in view order, or abstains.

The host retains caller identity, credentials, budgets, cancellation and parent correlation. The hook receives only the classification answer. Prioritized candidates are always drawn from the authorized candidate set. Normal ranking runs within the preferred group, and the other candidates remain available as ordinary fallback. The hook never adds a candidate or exempts one from admission policy. It has no restriction mode and does not cache classifications across requests.

## Configuration

Attach the hook to the pool whose members it orders. The binding must lend the prompt read-only (`prompt: ro`) and request the `request_text_complete` signal. The view must attest a complete text projection.

```yaml
hooks:
  complexity-router:
    kind: gate
    module: complexity
    prompt: ro
    user: no
    signals: [request_text_complete]
    timeout_ms: 1500
    on_error: weighted
    child_dispatch:
      revision: 1
      plane: decisions
      operation: POST
      target: /busbar/decisions/v1/classify
      target_binding: classifier
      max_input_bytes: 16384
      max_output_bytes: 65536
      max_children: 1
      timeout_ms: 1000
      max_budget_micros: 1000000
    settings:
      classifier_model: classifier
      mode: prefer
      min_confidence: 0.7
      missing_confidence: abstain
      previous_messages: 2
      max_input_bytes: 16384
      tiers:
        - label: easy
          description: Short requests requiring little reasoning
          examples: [Greet the user]
          candidates: [small]
        - label: hard
          description: Requests requiring several reasoning steps
          candidates: [large]

pools:
  chat:
    # ... members `small` and `large`, plus the pool's other keys ...
    hooks: [complexity-router]
```

`child_dispatch` is a core binding key, not a hook setting. `plane` is the serving plane's root term, `operation` and `target` select exactly one route on it, and `target_binding` is a member that route reaches. Core resolves and validates the instance, claim and binding, and the hook names none of them. Set the budget and deadline to your own limits. The hook has no network destination, credentials or provider API settings of its own, and a host with no child grant cannot classify.

### Settings

`settings` must be a JSON object. Unknown keys are refused (`R_CONFIG`), not ignored. String lengths are counted in UTF-8 bytes.

| Key | Type | Required / default | Constraint |
|---|---|---|---|
| `classifier_model` | string | required | 1–256 bytes. Sent as `model` in the classification request. |
| `tiers` | array of tier | required | 2–32 tiers, labels distinct. |
| `tiers[].label` | string | required | 1–128 bytes. |
| `tiers[].description` | string | required | 1–4,096 bytes. |
| `tiers[].examples` | array of string | `[]` | At most 16 items, each at most 4,096 bytes. |
| `tiers[].candidates` | array of string | required | 1–128 member selectors, each 1–256 bytes. Never sent to the classifier. |
| `min_confidence` | number | `0.7` | Finite, in `[0, 1]`. Inclusive minimum. |
| `missing_confidence` | `abstain` \| `accept` | `abstain` | What to do when the answer carries no `confidence`. Set `accept` for `nanojev` (which always returns `confidence: null`); `min_confidence` has no effect when `confidence` is absent. |
| `previous_messages` | integer | `0` | 0-32. Messages before the latest `user` message to include. Must be `0` for `gemini-decisions`, which rejects windows containing non-`user` messages. |
| `max_input_bytes` | integer | `16384` | 256–65,536. Bounds the entire serialized child request (see below). |
| `mode` | `prefer` | `prefer` | The only accepted value. |

`max_input_bytes` covers the whole child request, including JSON escaping, the model and the tier definitions. `open` refuses the settings unless the limit fits the fixed request metadata plus one `user` message containing a single unescaped ASCII character.

Settings are immutable for an opened instance. Core applies a change by opening a new instance with the new settings and swapping it in; there is no `configure` call. `open` is the plugin's own migration: the settings shape has not changed since 1.x and the plugin keeps no data, so there is nothing to convert.

## Request projection

The hook reads content only when the view's content type is `conversation1`; any other type abstains with `unsupported_content_type`. The hook names no plane.

The whole document is checked for malformed JSON, nesting deeper than the SDK's JSON depth limit, and structural errors such as a repeated `messages`, `tools`, `role` or `content` member, or a message missing `role` or `content`. A nonempty top-level `tools` array, or a nonzero `tool_count` or `has_tools` field, causes the hook to abstain.

The message window is contiguous. It ends at the latest `user` message and includes up to `previous_messages` messages immediately before it. Each message in the window must have role `user` or `assistant` and nonempty string content. Messages outside the window may have content parts, other roles or empty text. Other top-level document keys besides `messages` and `tools` (including a top-level `system` prompt) are ignored and not sent to the classifier, because the classification schema carries only `user` and `assistant` messages.

When targeting a `gemini-decisions` classifier, keep `previous_messages: 0`: that dialect rejects any window containing an `assistant` message, so a nonzero window causes ordinary multi-turn chats to abstain.

The child request is this hook's own classification schema, not any plane's request format. Top-level and tier keys are in the order shown. Within each message, `role` and `text` follow the order of `role` and `content` in the source message, so `content` before `role` yields `text` before `role`. Tier candidates are omitted:

```json
{"messages":[{"role":"user","text":"..."}],"model":"classifier","tiers":[{"description":"...","examples":["..."],"label":"easy"}],"version":1}
```

## Classifier response

Core runs the binding's granted child route, bills the caller and returns the route's status and body. Only a `200` response is read as a classification. Other HTTP statuses returned by the child route abstain with `classifier_unavailable`. A denied, over-limit, timed-out or unavailable child (including upstream `402`, `403`, and `429` statuses, which core maps to `Denied`) abstains with `child_refused_or_timed_out`.

The body must have `version` equal to `1`, a configured tier `label`, and one of these (`source`, `schema`) pairs:

| `source` | `schema` |
|---|---|
| `jev` | `jev-choice-v1` |
| `nanojev` | `nanojev-choice-v1` |
| `openai-decisions` | `openai-choice-v1` |
| `gemini-decisions` | `gemini-choice-v1` |

Unknown fields are rejected.

```json
{"version":1,"label":"easy","confidence":0.8,"source":"jev","schema":"jev-choice-v1"}
```

`confidence` and `probabilities` are optional, and JSON `null` counts as absent for both.

- **`confidence`:** if present, it must be in `[0, 1]`. A value below `min_confidence` abstains. If it is missing, the hook abstains unless `missing_confidence: accept`. Only `confidence` is compared against the threshold. Note that `nanojev` always yields `confidence: null`, so under the default `missing_confidence: abstain` it pays for every classifier call and abstains with `missing_confidence`; configure `missing_confidence: accept` when using `nanojev` (in which case `min_confidence` has no effect).
- **`probabilities`:** if present, it must map each configured tier label exactly once to a value in `[0, 1]`. The values must sum to 1 within the source's tolerance (`0.01` for `gemini-decisions`, `1e-5` for `nanojev`, `1e-6` otherwise), plus a rounding allowance of one `f64` epsilon per term. The chosen label's probability must be at least as high as every other tier's.

A number too large for an `f64`, such as `1e400`, does not parse. In either field of an answer that names a supported schema it is `malformed_result`, not a range error.

## Abstention reasons

Every decision failure abstains, so core's default order applies. The one exception is a failure to write the opinion itself (the opinion output is full), which returns an error to core and logs no reason. When `DEBUG` logging is enabled, the hook logs the reason code and nothing else.

| Reason | Cause |
|---|---|
| `view_malformed` | The view, a projection field or a candidate record is malformed (checked before any child request). |
| `unsupported_tool_projection` | The request declares tools. |
| `prompt_not_granted` | No content document was lent. |
| `unsupported_content_type` | The content type is not `conversation1`. |
| `incomplete_text_projection` | `request_text_complete` is absent or not `1`. |
| `unsupported_message_projection` | The document is malformed, not a JSON object, too deeply nested or structurally invalid, or a windowed message is unsupported. |
| `missing_user_request` | The document has no `user` message. |
| `input_byte_limit` | The serialized child request would exceed `max_input_bytes`. |
| `request_allocation_failed` | Allocation of the child request buffer failed. |
| `no_candidates_match_any_tier` | No candidate matches any configured tier (checked before any child request). |
| `uniform_candidate_tiers` | Fewer than two candidates exist or all candidates share identical tier membership, so classification cannot change routing order (checked before any child request). |
| `child_refused_or_timed_out` | The CHILD step was denied (including `402`, `403`, and `429` mapped by core), over limit, timed out or unavailable. |
| `classifier_unavailable` | The child route returned a non-`200` HTTP status not mapped to a denied CHILD step. |
| `unsupported_result_schema` | The answer's `version`, `source` and `schema` are readable but are not a supported combination. This applies whatever the answer's other fields are. |
| `malformed_result` | The answer does not parse, or it names a supported schema but has unknown fields or a field of the wrong type (including a non-numeric `probabilities` value or a number beyond the `f64` range). |
| `unknown_tier` | The answer's `label` is not a configured tier. |
| `invalid_probability_schema` | The `probabilities` map parses but breaks its rules: each tier exactly once, each value in `[0, 1]`, summing to 1. |
| `choice_contradicts_probabilities` | Another tier has a higher probability than the chosen label. |
| `invalid_confidence` | `confidence` is outside `[0, 1]`. |
| `low_confidence` | `confidence` is below `min_confidence`. |
| `missing_confidence` | `confidence` is absent and `missing_confidence` is `abstain`. |
| `no_authorized_candidates` | The chosen tier matches none of the view's candidates. |
| `point_not_served` | The hook was invoked at a point other than `POINT_ROUTE`. |

Every reason above `child_refused_or_timed_out` in this table is decided before the classifier is asked, which avoids the child's latency and usage. The host memoizes the single child result for the whole admitted parent request, including retries and failover. A child that incurred usage is billed to the caller by core, even if the hook rejects its answer or it times out.

## Security

- **Fail-closed:** every unreadable, unsupported, oversized or untrusted input, and every classifier failure, results in an abstain. A full opinion output instead returns an error to core. The hook never widens the candidate set.
- **No egress of its own:** the plugin opens no socket and states no endpoint. Its only host request is the CHILD step, and the payload is the only thing it names. Core picks the plane, route, member and credential from the `child_dispatch` grant.
- **No billing logic:** only core prices, holds and settles. A test (`hook-complexity/tests/child_billing_rule.rs`) asserts that the production source asks exactly one Need and contains no billing vocabulary.
- **Wiped buffers:** the child request is built in a `SecureVec` that never holds more than `max_input_bytes` and is wiped before the opinion is written.
- **No unsafe code:** both crates use `#![forbid(unsafe_code)]`.
- **Signed distribution:** dropped-in first-party tarballs carry a release seal that is verified through the two ECDSA P-256 root keys embedded in the production binary; see [verify](https://github.com/GetBusbar/busbar/blob/main/docs/verify.md).

Report vulnerabilities as described in [SECURITY.md](SECURITY.md).

## Packaging & conformance

The workspace has two crates. The `busbar-hook-complexity` rlib is the linked plugin and exports `PLUGIN`. The `busbar-hook-complexity-plugin` cdylib re-exports that same header and, with the `dropped-in` feature, exports it as `busbar_plugin`. The only Busbar dependency is `busbar-plugin-sdk`.

The hook, migration and open conformance cases in [`testing/conformance/cases.toml`](testing/conformance/cases.toml) run against the built release image. They cover the hook suite, `open` as its own migration, and refusal of unknown keys and malformed settings with `R_CONFIG`. Unit tests cover settings validation, request projection, classification and routing with scripted CHILD responses. A wire golden test, [`hook-complexity-plugin/tests/wire_golden.txt`](hook-complexity-plugin/tests/wire_golden.txt), pins the image's wire output.

## Contributing & license

See [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under Apache-2.0; see [LICENSE](LICENSE) and [NOTICE](NOTICE).

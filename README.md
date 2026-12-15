<!-- fleet:header:begin (rendered by `busbar-release plugin heal` from example-private/busbar-release template/ and busbar's plugins.yaml; edit it there) -->
# busbar-hook-complexity

Classifies completed request text through a bounded decisions child and prioritizes eligible candidates.

| kind | alias | crate | busbar | license |
|---|---|---|---|---|
| `hook` | `complexity` | `busbar-hook-complexity-plugin` | 1.6.0 (pinned in `.busbar-ref`) | Apache-2.0 |

<!-- fleet:header:end -->

A text-classification routing hook using an admitted, bounded child request to a classifier route the operator binds. The host retains caller identity, credentials, budgets, cancellation and parent correlation. The hook receives only the normalized classification answer.

Unknown labels, unsupported schemas, unavailable classifiers, timeouts, unsupported projections and oversized input all cause the hook to abstain. The plugin logs the reason at `DEBUG` when that level is enabled.

Accepted tiers prioritize only members already present in the authorized candidate set. Normal ranking operates within the preferred group, then ordinary fallback candidates remain available. No candidate is added or made exempt from admission policy. After validating the projected request and its byte limit, the hook checks the candidate records. A malformed record causes it to abstain with `view_malformed`. If no candidate matches any configured tier, it abstains with `no_candidates_match_any_tier`. Both reasons occur before the hook submits a classifier request, avoiding that child's latency and any usage charges. If the classifier picks a tier that matches none of the authorized candidates, the hook abstains with `no_authorized_candidates` after classification. Restriction mode and cross-request classification caching are not provided.

## Configuration

Attach this hook to the member group whose candidates it orders. Set `prompt: ro` and include `request_text_complete` in `signals`. The view must explicitly attest a complete text projection. The hook abstains if the signal is absent or false or if the request contains tools.

The hook checks the whole `conversation1` document for malformed JSON and structural errors, such as a repeated `role` or `content` field or a message missing its `role` or `content`. Its contiguous window ends at the latest user message and includes up to `previous_messages` immediately preceding messages. Each message in the window must have role `user` or `assistant` and nonempty text content. Messages outside the window may contain content parts, other role names or empty text. The hook abstains for malformed documents, unsupported messages in the window or serialized child requests over the byte limit.

```yaml
hooks:
  complexity:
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
```

`child_dispatch` is core's key, not a hook setting: `plane` is the serving plane's root term, `operation` and `target` select exactly one route of it, and `target_binding` is a member that route reaches. Core resolves and validates the instance, claim and binding; the hook names none of them. Set the budget and deadline to the operator's limits. The hook has no independently selected network destination, credentials or provider API settings. A host with no child grant cannot classify.

The plugin checks string lengths in UTF-8 bytes.

- `classifier_model` must be 1–256 bytes.
- Configure 2–32 tiers with distinct labels of 1–128 bytes each. Each description must be 1–4,096 bytes.
- Each tier allows up to 16 examples of at most 4,096 bytes each and requires 1–128 candidate selectors of 1–256 bytes each.
- `previous_messages` accepts 0–32 and defaults to 0.
- The hook's `max_input_bytes` accepts 256–65,536 and defaults to 16,384. It bounds the entire serialized child request, including JSON escaping, the model and the tier definitions. The hook refuses the settings at open unless this limit fits the fixed request metadata and one user message with a single unescaped ASCII character.

Settings are immutable for an opened hook instance. Core applies a configuration change by opening a new instance with the new settings and swapping it in (there is no `configure` call); a settings shape this plugin does not know (a newer key) is refused, not ignored. `open` is the plugin's own migration: the settings shape has not changed since 1.x and the plugin keeps no data, so there is nothing to convert. The host memoizes the single child result throughout the admitted parent request, including retries and failover. A child that incurred usage is billed even if its answer is rejected or times out.

The MIN-3 `hook` plugin serves `POINT_ROUTE` through `on_io` and claims the strategy word `complexity` (`D_WORD`). It reads the optional `tool_count` and `has_tools` and the required `request_text_complete` projection fields (`P_FIELD`, decimal text), the content document (`CONTENT`) when its declared type (`S_CONTENT_TYPE`) is `conversation1` with an optional top-level `tools` array, and each CANDIDATE's member record (`C_MEMBER`). A view of any other content type abstains (`unsupported_content_type`); the hook names no plane. The child request is this hook's own classification schema (`{"messages": [..], "model": <classifier_model>, "tiers": [..], "version": 1}`), not any plane's request format. Its answer is VERDICT (prioritize or abstain) and, for a preference, ORDER.

## Classifier response

The hook sends the request body through core's CHILD step (`need::op::CHILD`). Core runs the binding's granted child route, bills the caller and returns the route's status and body. The hook reads a classification only from a 200 response. Any other status causes `classifier_unavailable`. A denied, over-limit, timed-out or unavailable child causes `child_refused_or_timed_out`.

The JSON body requires `version` equal to `1`, a configured tier `label`, and one of the accepted (`source`, `schema`) pairs (`jev`, `jev-choice-v1`), (`nanojev`, `nanojev-choice-v1`), (`openai-decisions`, `openai-choice-v1`), or (`gemini-decisions`, `gemini-choice-v1`). The hook rejects unknown fields.

```json
{"version":1,"label":"easy","confidence":0.8,"source":"jev","schema":"jev-choice-v1"}
```

`confidence` and `probabilities` are optional. The hook treats JSON `null` as absent for either field. Confidence must be finite and in `[0,1]`, with an inclusive default minimum of 0.7. Missing confidence causes the hook to abstain unless `missing_confidence` is set to `accept`. If supplied, the probability map must have one finite value in `[0,1]` for each configured tier and sum to 1 within an inclusive tolerance of `1e-6`, with a small allowance for floating-point rounding. The chosen tier's probability must be at least as high as every other tier's. The hook uses only the `confidence` field for the confidence threshold.

## Packaging

The `hook-complexity` rlib and `hook-complexity-plugin` cdylib share one plugin header (`PLUGIN`). CI builds the dropped-in image with the `dropped-in` feature on the plugin crate, in release. The only Busbar dependency is `busbar-plugin-sdk`; the hook and migrate conformance suites run from `testing/conformance/cases.toml` against the built image. The routing tests use scripted CHILD responses.

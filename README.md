<!-- fleet:header:begin (rendered by `busbar-release plugin heal` from example-private/busbar-release template/ and busbar's plugins.yaml; edit it there) -->
# busbar-hook-complexity

Classifies completed request text through a bounded decisions child and prioritizes eligible candidates.

| kind | alias | crate | busbar | license |
|---|---|---|---|---|
| `hook` | `complexity` | `busbar-hook-complexity-plugin` | 1.6.0 (pinned in `.busbar-ref`) | Apache-2.0 |

<!-- fleet:header:end -->

A text-classification routing hook using an admitted, bounded child request to a classifier route the operator binds. The host retains caller identity, credentials, budgets, cancellation and parent correlation. The hook receives only the normalized classification answer.

The default threshold is 0.7, inclusive. Missing confidence abstains; `missing_confidence: accept` explicitly permits a classifier without confidence. Scores must be finite within `[0,1]`. Complete normalized probabilities are validated when present; this implementation never invents confidence from scores or probabilities. Unknown labels, unsupported schemas, unavailable classifiers, timeouts, unsupported projections and oversized input all abstain with a reason in the plugin log.

Accepted tiers prioritize only members already present in the authorized candidate set. Normal ranking operates within the preferred group, then ordinary fallback candidates remain available. No candidate is added or made exempt from admission policy. Empty intersections abstain. Restriction mode and cross-request classification caching are not provided.

## Configuration

Attach this hook to the member group whose candidates it orders. The deployment supplies both `prompt: ro` and `request_text_complete` in `signals`. The view must explicitly attest a complete text projection; an absent or false signal abstains. The hook never reads raw request bodies. Tool-bearing requests abstain. The latest user message and at most `previous_messages` earlier user/assistant messages are classified; a window exceeding the byte bound is skipped rather than silently truncated.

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
      target: /classify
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

Settings are immutable for an opened hook instance. Core applies a configuration change by opening a new instance with the new settings and swapping it in (there is no `configure` call); a settings shape this plugin does not know (a newer key) is refused, not ignored. `open` is the plugin's own migration: the settings shape has not changed since 1.x and the plugin keeps no data, so there is nothing to convert. The host memoizes the single child result throughout the admitted parent request, including retries and failover. A child that incurred usage is billed even if its answer is rejected or times out.

The hook is a MIN-3 `hook` plugin: it serves `POINT_ROUTE` through `on_io`, claims the strategy word `complexity` (`D_WORD`) and reads the generic hook view's records: the projection fields (`P_FIELD`) `tool_count` and `request_text_complete` (decimal text), the content document (`CONTENT`) only when the view states its type (`S_CONTENT_TYPE`) as `conversation1`, the one type this hook reads, and the CANDIDATE records, each named by its member (`C_MEMBER`). A view of any other content type abstains (`unsupported_content_type`); the hook names no plane. The child request is this hook's own classification schema (`{"messages": [..], "model": <classifier_model>, "tiers": [..], "version": 1}`), not any plane's request format. Its answer is VERDICT (prioritize or abstain) and, for a preference, ORDER.

## Packaging

The `hook-complexity` rlib and `hook-complexity-plugin` cdylib share one plugin header (`PLUGIN`). CI builds the dropped-in image with the `dropped-in` feature on the plugin crate, in release. The runtime Busbar dependency is only `busbar-plugin-abi`; tests use `busbar-plugin-test` (the hook and migrate suites, and the R131 scan).

The classifier is asked through core's CHILD step (`need::op::CHILD`): the hook sends only the request body; core runs the binding's granted child route, bills the caller and answers the route's status and body. Only a 200 is a classification; any other status abstains (`classifier_unavailable`), and a denied (no grant), over-limit, timed-out or unavailable child abstains (`child_refused_or_timed_out`). The decision is tested through a scripted CHILD answer. No live-provider quality, latency, savings or accuracy claim is made by these source fixtures.

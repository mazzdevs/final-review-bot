# final-review-bot

A small Rust CLI for **compact, source-grounded PR explanations followed by independent Jev grading** inside Flux. Workflows are JSON, not executable scripts.

The default workflow makes **two paid calls**: one explanation, then one `typesafe/jev-router` ADR-0002 review. No explanation continuations, automatic retries, reviewed-code execution, test execution, flag changes or PR writes.

## Architecture

```mermaid
flowchart LR
  GH[GitHub: pinned heads + merge bases] --> S[Complete private snapshot]
  S --> P[Local task-specific excerpts]
  P --> C[Whole-plan cost admission]
  C --> E[One compact explanation]
  E --> J[One Jev review + visible source]
```

- **Private snapshot:** complete diff, changed head/base files, explicit context, immutable revisions, hashes and completeness checks.
- **Explanation packet:** complete diff, test setup headers, static added-test inventory and explicit context. Large unchanged contracts/registries and redundant before-files are not resent.
- **Judge packet:** browser/LD/shared-state excerpts and explicit context, plus the compact explanation. It does not receive the full source snapshot or full diff.
- **Provenance:** contiguous excerpts have original source revisions, content hashes and visible line ranges. Full omission inventories stay private; model inputs disclose head/context omissions and the selection limitations. A quotation must exist in an excerpt actually shown to the judge.
- **Completeness limits:** all changed lines remain in the explanation's diff. Oversized packets fail before spending, not by silently dropping changes. Selected excerpts may omit dependencies; the model must disclose uncertainty rather than invent context or treat absence as proof.

## Build

Linux/Flux prerequisites: Rust **1.89+**, installed `gh`, `curl`, GNU `timeout`, `sha256sum`, and GitHub authentication. Only `serde` and `serde_json` are Rust dependencies.

```sh
cargo build --release --locked
./target/release/final-review-bot --help
```

Use Flux's existing `OPENROUTER_API_KEY` and `GH_TOKEN`/`GITHUB_TOKEN`. Never put credentials in arguments or workflows. The tool does not extract the GitHub token.

## Preview without spending

```sh
final-review-bot run --dry-run \
  --pr example-org/app#123 \
  --summary-model openai/gpt-6.1-sol
```

`--dry-run` builds private evidence packets and **`cost-plan.json`**, using unpaid GitHub reads and public model-price metadata. It needs no OpenRouter key, cannot dispatch model calls, and returns `planned`, not a review verdict. Dry-run evaluation never claims expected labels matched.

For an existing private snapshot, verify its source hashes and plan without fetching the PR again:

```sh
cargo run --locked --example plan_snapshot -- \
  "$HOME/private/evidence.json" "$HOME/private/new-plan" openai/gpt-6.1-sol
```

This example also disables paid dispatch; it may read the pinned rubric and public pricing metadata. It does not assert the historical PR head is still current.

## Review a PR or set

```sh
final-review-bot run --pr example-org/app#123

final-review-bot run \
  --pr example-org/frontend#123 --pr example-org/backend#456 \
  --summary-model openai/gpt-6.1-sol \
  --context-path e2e/fixtures/flags.ts
```

A PR set shares one explanation and its judges. Without `--pr`, `gh pr view` discovers only the current Git checkout's PR—not every PR associated with Flux, private sessions or chat history.

Explanation-model precedence: `--summary-model`, `FINAL_REVIEW_MODEL`, then `PI_MODEL` **only with `PI_PROVIDER=openrouter`**. No silent model/provider substitution. Each judge has its own explicit JSON model.

Unchanged tests/harnesses require repeated `--context-path PATH`; explicit context is sent completely or refused as too large. In a multi-repo PR set use `--context-path 'example-org/frontend::e2e/fixtures/flags.ts'` to scope a file to that repository; unscoped paths apply to every selected repository. An unknown repository scope is rejected before spending. `--expect-head SHA` pins each PR in the same order. A moving or unexpected head fails before model calls.

To review uncommitted/untracked local fixes on top of a PR without committing or pushing, pass `--local-dir PATH` (or `--local-dir 'example-org/frontend=PATH'` in a multi-repo PR set). The local checkout's `HEAD` must match the PR's pinned head SHA and contain its merge-base commit; local dirty/untracked edits are overlaid into the private snapshot and marked as `local-working-tree` in the evidence report. `--local-dir` is not accepted by `eval`.

## Sub-$0.50 cost design—not a billing guarantee

The invocation budget defaults to **$0.49**; `--budget-usd` may lower it or, for larger plans such as the ADR judge, raise it to at most $1.00. Evaluation cases share that budget.

Before the first paid request, the bot estimates the entire explanation-plus-judges plan, including maximum explanation space in the judge input. Each actual request is checked again. Reservations include bounded output, a **25% margin**, and an input heuristic of **UTF-8 bytes / 3 +512 framing tokens**. Cache discounts are not assumed; eligible long-context pricing tiers are considered conservatively.

**Jev's upfront routing price is unknown.** Its reservation explicitly assumes **$10/M input +$30/M output**, then applies the margin. This is a conservative planning assumption, **not a verified rate or upper bound**. The planner warns and records it; unknown prices are never treated as free. Other models need valid public price metadata.

Reservations are not refunded because a call happened to be cheap. Reported costs above the reservation increase committed spend. Unknown actual billing or an unexpected overrun stops further requests and preserves the response privately.

**This is estimated admission, not a provider-enforced financial cap.** Token estimates, changing rates or unknown routing charges can still cause an overrun. Do not claim a measured sub-$0.50 bill from a dry run. A run that cannot fit the plan is refused before its next paid request; split the PR set or reduce explicit context instead of silently changing models or omitting changes.

The default output limits are 3,000 explanation tokens and 1,800 judge tokens. Compact reports still cover individual changed tests: setup, mocks, action, assertions and limitations. Static added JS/TS titles must appear, but dynamic/parameterized/other-language tests are not universally inventoried. The old proportional line quota and `--min-lines` option are removed. Truncated/incomplete output is an error, not an excuse for another paid call.

## JSON workflow and private ADR

```sh
final-review-bot workflow
final-review-bot run --workflow workflows/final-review.json --pr example-org/app#123
```

**Schema v2** supports one root `summarize` task and ordered `judge` tasks depending on it. The bundled workflow has one judge. IDs, dependencies, models, token limits, rubric SHAs and criteria are validated. Old schema-v1 continuation/line-quota fields are rejected. Additional judges consume the same budget and each make one call.

The bundled rubric is pinned in the owner's private `mazzdevs/mazzdevs-swe-preferences` repository. Your `gh` identity needs access, or supply your own workflow/rubric. ADR text is fetched privately, never embedded in public source. Named `## Example` sections and everything after them are excluded to avoid leaking evaluation answers.

The bundled judge packet is LD/E2E-focused. Other policies may need additional explicit context. Default-on loops and unit mocks do not establish flag-ON E2E coverage. Shared initialization needs ambient load, untouched dirty/Save state and navigation coverage; explicit OFF evidence matters where compatibility is claimed. Existing pinned tests can suffice; a new test file is not inherently required.

Verdicts: `pass`, `fail`, `insufficient`, `not_applicable`. Passing criteria need exact visible head/context quotations **and exact quotations of the explanation claims being assessed**. Both are checked locally; invented summary/source quotations or a met finding without a claim link are rejected. The explanation and PR description are not source proof. Grades remain advisory, not execution records, human approval or merge readiness. Omitted necessary context should produce `insufficient`, not a guessed pass.

## ADR standard judge

One private JSON file can drive a single Jev call that rates a PR against **every** ADR in a policy repository:

```sh
final-review-bot run --workflow workflows/adr-standard.json \
  --standard "$HOME/private/adr-standard.json" --budget-usd 1.00 \
  --pr example-org/app#123 --summary-model google/gemini-3.8-flash
```

The workflow's `adr_judge` task is the only judge and requires `--standard`; `--standard` is rejected for other workflows and for `eval`. The standard is schema-validated (`schema_version: 1`, `deny_unknown_fields`) and pinned to a source repository commit. Each ADR also has a `judging` block: optional `pass_score` override, `evidence_sources` (`diff`, `pr_description`, `context`) that a passing quotation must come from, and `blocking` (a non-blocking ADR is rated and reported but cannot fail the run). Each ADR has an `id`, `slug`, `title`, `category`, pinned `source_path` + `source_sha256`, `requirements`, `pass_criteria`/`fail_criteria`, and `applicability`: `target_repos`, `artifact_types`, `file_globs`, `content_signals`, `applies_when`, `not_applicable_when`. Keep real standards outside this repository.

**Where the standard lives (for now).** The Loyalty & Marketing ADR standard is `standards/adrs.json` in the private `GetDutchie/loyalty-marketing-policies` repository, regenerated from its ADRs with `python3 standards/build_standard.py`. The bot does not fetch or discover it: check out that repository at `main` and pass `--standard <checkout>/standards/adrs.json`.

**Applicability is a hybrid.** Locally and deterministically, each ADR gets a hint (`adr-hints.json`) from structure only: artifact type must include `pull_request`, a target repository must match, a changed path must match a file glob (`*`, `**`, `?`), and, when `content_signals` exist, one must appear in the diff or PR description. Jev receives the hints and every ADR's full text, and its structured verdict is authoritative; each `adr-ratings.json` entry records `hint`, `hint_overridden`, and Jev's own one-sentence `applicability`. Pure Jev evaluation would make N/A irreproducible; pure deterministic gating would miss semantic conditions such as "new logic" or "metrics surface".

**`adr-ratings.json`** (0600, in the run directory) has `summary` and one `adrs[]` record per standard ADR, so N/A ADRs always appear. `status` is `pass|fail|insufficient|not_applicable`; `rating` is an integer 0–10 for `pass` (≥ `pass_score`) and `fail` (< `pass_score`), and `null` for `insufficient` and `not_applicable`. The summary counts applicable vs. not applicable ADRs and averages only rated ADRs, so N/A neither inflates nor penalizes. Local validation requires exactly one entry per ADR, no unknown IDs, no N/A/insufficient rating, a `pass` quotation, and every quotation to be an exact substring of a visible source (complete diff, PR description, explicit context). The PR description is an author claim: it proves what the author wrote (for example required sections), not behavior. The run outcome is `fail` if any ADR fails, else `insufficient`, `pass`, or `not_applicable`.

The judge packet holds the complete diff, PR description and explicit context only; changed-file bodies are represented by the diff. With 18 ADRs Jev needs a larger output allowance (`max_output_tokens` 8000 in the bundled workflow), so an ADR run reserves roughly $0.7 under the assumed Jev price. `--budget-usd` accepts up to **$1.00** (default stays $0.49); this is still an estimate, not a billing cap.

Explanation requests ask for low reasoning effort, and the bundled ADR workflow allows 6000 explanation tokens, because reasoning tokens count against the output limit and a tight limit can leave empty text; such a response now keeps its usage receipt (cost, tokens, `reasoning_tokens`) and then fails without retry.

## Privacy and artifacts

Fresh **0700** directories under `$HOME/.local/state/final-review-bot/`, **0600** files:

- `evidence.json`: complete private snapshot;
- `explanation-packet.json`, `judge-packet.json`: excerpts and full local omission manifests;
- `cost-plan.json`: planned calls, prices/assumptions, estimates and existing reservations;
- `explain.md`, rubric provenance, raw judge JSON and validated `report.json`;
- per-call request/start/receipt files and executable/workflow hash manifest;
- `events.jsonl`: timestamped, sequenced journal written and synced as stages/requests/receipts/validations complete, not reconstructed after the run;
- `evidence.md`: per-criterion findings, linked explanation claims, exact source quotations, pinned GitHub line links, rubric provenance, gaps and non-execution caveats. Evaluation roots also link each case report.

`--out-dir` must be new. Never commit real evidence, private ADRs or reports. API credentials travel to curl on stdin, not argv/files; large request bodies use separate private files. HTTPS endpoint is fixed, redirects disabled, response/time/size bounds applied, and current environment credential values screened. This is not a universal secret scanner or a guarantee against model prompt injection.

Watch a running invocation with `tail -f "$RUN_DIR/events.jsonl"`. Events reference private request/receipt artifacts and contain stage/cost/validation metadata, not raw prompts, authorization headers or provider error bodies. Once finished, open `$RUN_DIR/evidence.md`; failed/planned runs explicitly say when no judge verdict was accepted. Journaling begins once the fresh artifact directory exists, so an earlier argument/auth/output-directory error may have no journal.

Render a saved run without any network/model calls:

```sh
cargo run --locked --example render_evidence -- "$HOME/private/existing-run"
```

This creates a new `evidence.md` and refuses to overwrite one. Historical responses lacking summary links are marked legacy and never acquire invented claim quotations or retrospective events. Exact quotes/hashes establish artifact consistency, not formal semantic proof or browser execution. Full prompts and raw responses remain separate private artifacts.

Use `--timeout-seconds 900` for slow requests (30–1800; default 300). A timeout can still be billed and is never automatically retried.

## Evaluation and offline checks

`final-review-bot eval --cases "$HOME/private/cases.json" --dry-run` plans 2–12 cases without paid calls. Remove `--dry-run` only after approving the spending assumptions. Case JSON has `version:1` and entries with `id`, `prs`, immutable `heads`, optional `context_paths`, `expected`, and optional `min_score`/`max_score`. Expected labels stay local and are never sent to models. Real cases/reports belong outside this repository. Evaluation does not support ADR-standard workflows.

Run exits: 0 pass/not-applicable/**planned**, 1 failed review, 2 operational/incomplete, 3 insufficient. Actual evaluation exits 0 only when every expected verdict/range matches; `not_applicable` is not a compliant positive. Dry-run evaluation reports `all_planned`, with `all_matched:null`.

```sh
cargo fmt -- --check
cargo test --locked
cargo build --locked --examples
cargo build --locked
python3 -m unittest discover -s tests -v
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

Synthetic tests use fake GitHub/OpenRouter transports, not real credentials, PR source or paid models. CI never uploads runtime artifacts. Historical old-architecture calibration does not establish the quality or actual cost of this rework; live recalibration requires separate authorization.

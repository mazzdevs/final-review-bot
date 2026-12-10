# final-review-bot

A small Rust CLI for **very detailed PR explanations followed by independent Jev reviews**, intended to run inside a Flux instance. Workflows and tasks are JSON, not executable scripts.

The bundled workflow has two tasks:

1. **`explain`** — describe the changes in accessible language, including before/after behavior, inferred rationale, every changed file, individual tests, their setup/mocks/assertions, and what the evidence does not prove.
2. **`ld-e2e`** — one `typesafe/jev-router` request grading the explanation **and pinned source evidence** against ADR 0002 about explicit LaunchDarkly E2E mocks.

The bot does not run reviewed code, execute tests, change flags, post reviews, approve or merge PRs. A high grade is advisory, not proof of correctness.

## Build

Linux/Flux prerequisites: Rust **1.89+**, `gh`, `curl`, GNU `timeout`, `sha256sum`, and GitHub authentication. Only `serde` and `serde_json` are Rust dependencies.

```sh
cargo build --release --locked
./target/release/final-review-bot --help
```

Use the existing `OPENROUTER_API_KEY` and `GH_TOKEN`/`GITHUB_TOKEN` injected by Flux. Never paste credentials into arguments or workflow files. `gh` handles GitHub authentication; this tool never extracts its token.

## Review a PR or a set

```sh
final-review-bot run --pr example-org/app#123

final-review-bot run \
  --pr https://github.com/example-org/frontend/pull/123 \
  --pr example-org/backend#456 \
  --summary-model openai/gpt-6.1-sol
```

Without `--pr`, `gh pr view` discovers the PR for the **current Git checkout**. The bot does not guess all PRs associated with an instance, read Flux chat history or inspect private agent sessions. Supply each related PR explicitly.

Explanation model precedence: `--summary-model`, `FINAL_REVIEW_MODEL`, then `PI_MODEL` **only if `PI_PROVIDER=openrouter`**. There is no silent provider mapping or model fallback. Judge models are configured per JSON task.

### Depth and source context

By default, 100 added/deleted diff lines require **1,000–2,000 substantive explanation lines**. A substantive line has at least five words. Blank lines and short headings do not count. Smaller changes have a 100-line floor. Explanations outside the requested band, with excessive exact repetition, missing changed-file paths, or a truncated final continuation are incomplete; no judge runs.

One explanation task can make up to six bounded continuation calls. Each judge task makes exactly one call, with no automatic retry. This is a mechanical depth check, not a guarantee that all prose is useful or all tests were correctly understood.

```sh
final-review-bot run --pr example-org/app#123 \
  --context-path e2e/fixtures/flags.ts \
  --context-path e2e/customer-profile.spec.ts \
  --expect-head 0123456789abcdef0123456789abcdef01234567
```

Changed files, their merge-base versions and a complete diff are collected automatically. The base-branch tip is recorded separately; it is not assumed to equal the diff's merge base. **Unchanged E2E tests and harnesses must be supplied with repeated `--context-path` options.** Paths resolve at each PR's pinned head. For different repos with different harness paths, use separate runs.

No evidence is silently truncated: PRs over 200 files, evidence over 2 MiB, unsupported binary/secret-file changes, missing requested context, diff-total mismatches and moving heads fail closed. This deliberately limits very large reviews. Explanations exceeding 10,000 required lines need a smaller PR set or an explicit `--min-lines N` depth override. Overrides are recorded; they are not equivalent to the default depth.

## Workflows and ADR access

```sh
final-review-bot workflow
final-review-bot run --workflow workflows/final-review.json --pr example-org/app#123
```

Version 1 supports one root `summarize` task and ordered `judge` tasks, each depending on that explanation. IDs, dependencies, task types, rubric SHAs, output-token limits and thresholds are validated before model calls. Unknown fields and arbitrary shell tasks are rejected. Add another grading task by supplying its rubric, criterion IDs, model and threshold in JSON.

The bundled rubric references the owner's **private** `mazzdevs/mazzdevs-swe-preferences` repository at an immutable commit. Your `gh` identity needs access, or you must supply a workflow referencing your own ADR. Rubrics need a substantial `## Decision` section. ADR text is fetched privately at runtime, not embedded in this public repository. Rubric access is checked before spending on explanations.

Named `## Example` sections and everything following them are excluded from model input to avoid exposing known evaluation answers. Provenance retains source revision and full/normative content hashes.

For ADR 0002, passive default-on loops and unit-only mocks cannot establish new-path E2E coverage. Shared page initialization changes need explicit flag-ON ambient load, untouched dirty/Save state and navigation checks. OFF coverage is judged where applicable. Existing pinned E2E evidence can satisfy the rule; adding a new test file is not inherently required.

Strict verdicts are `pass`, `fail`, `insufficient` or `not_applicable`. Scores are integer 0–10 for pass/fail and null otherwise. Passing criteria require exact quotations from pinned source, not the explanation or PR description. Quotes and criterion completeness are checked locally; semantic relevance still relies on the model.

## Private artifacts and costs

Default output is a fresh **0700** directory under `$HOME/.local/state/final-review-bot/`, with **0600** files:

- `evidence.json`: revisions, source content, hashes and limitations;
- `explain.md` and continuation parts: the long human-readable explanation;
- rubric provenance, raw judge JSON and validated `report.json`;
- per-call private request, started and receipt files: exact prompts, requested/returned models, token usage and reported cost;
- `manifest.json`: tool version, executable hash, workflow hash and start time.

The CLI prints an outcome and artifact path rather than flooding the terminal. `--out-dir` must name a new directory. Never commit or publish reports containing private source. PR descriptions are mutable, hashed author claims, not historical CI evidence. No source inspection proves tests actually ran.

`--max-calls` defaults to **12 across the entire invocation**, including evaluation cases. Each call has an output-token limit, a five-minute network timeout by default and bounded response size. Use `--timeout-seconds 900` for slower, large-context reviews (allowed range 30–1800); the chosen timeout is recorded per attempt. A timed-out request can still be billed, and increasing its timeout does not retry it automatically. `--budget-usd 5` stops before the next call once *reported* cost reaches $5. **It is a spending target, not a billing cap**: routing prices may be unknown, a single call can cross it, and failed requests can still be billed. There are no automatic paid-call retries. Receipts distinguish unpriced calls rather than treating them as free.

Credentials travel to curl in stdin configuration, not argv or files. Large prompt bodies use separate private `0600` JSON files to avoid curl's configuration-line length limit; those files contain no authorization header. The fixed OpenRouter HTTPS endpoint does not follow redirects. Current environment credential values are screened out of prompt inputs; this is not a general secret scanner. Treat every PR and generated explanation as untrusted data. Prompt separation and citation checks cannot eliminate model prompt-injection risk.

## Evaluate without leaking answer labels

Keep case definitions and real reports outside this public checkout. Example structure, using placeholder PRs and SHAs:

```json
{
  "version": 1,
  "cases": [
    {
      "id": "missing-explicit-mock",
      "prs": ["example-org/app#123"],
      "heads": ["0123456789abcdef0123456789abcdef01234567"],
      "context_paths": ["e2e/fixtures/flags.ts"],
      "expected": "fail",
      "max_score": 4
    },
    {
      "id": "explicit-coverage",
      "prs": ["example-org/app#124"],
      "heads": ["abcdef0123456789abcdef0123456789abcdef0123"],
      "context_paths": ["e2e/fixtures/flags.ts"],
      "expected": "pass",
      "min_score": 8
    }
  ]
}
```

```sh
final-review-bot eval --cases "$HOME/private/review-cases.json" --max-calls 12
```

Expected labels and score ranges are compared locally, **never sent to the models**. Cases may specify a recorded `min_lines` override for cost-bounded large-PR calibration; a CLI override takes precedence. Operational failures stop the suite and are not passes. `not_applicable` is never counted as a high-scoring positive. A small calibration suite is not a general accuracy or stability benchmark.

Run exits: **0** pass/not-applicable, **1** failed review, **2** operational/incomplete, **3** insufficient evidence. Eval exits **0** only if every case matches its expected verdict and score range; inspect the JSON to distinguish mismatches from errors.

## Offline development checks

```sh
cargo fmt -- --check
cargo test --locked
cargo build --locked
python3 -m unittest discover -s tests -v
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
```

Python is only used by the dependency-free offline test harness, not the CLI. Synthetic fake-gh/fake-curl tests never access real GitHub, private ADRs or paid models. CI runs these checks without an OpenRouter key and never uploads private run artifacts.

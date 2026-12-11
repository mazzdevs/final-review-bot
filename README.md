# final-review-bot

> **An evidence-grounded AI code reviewer that has to show its receipts.**

`final-review-bot` is a lightweight Rust CLI (dependencies: `serde` and `serde_json` only) for reviewing GitHub pull requests—and optional unpushed local fixes—against written engineering standards.

Instead of asking one LLM *"does this look good?"*, it splits every review into **three distinct roles**:

1. **Narrator (AI #1 · Chat model):** Reads the full diff and writes a plain-English explanation of what changed, what the tests actually check, and what remains unproven.
2. **Inspector (AI #2 · OpenRouter Decisions API):** Evaluates every criterion or ADR in parallel in **one** typed `POST /api/alpha/decisions` call (`google/gemini-decision-1` by default, drop-in compatible with `typesafe/jev-1.14`), returning calibrated probabilities and 0–10 expected scores with `$0` output tokens. (Custom workflows can also opt into `"api": "chat"` for generative JSON judges with verbatim code quotes.)
3. **Fact-Checker (Local Rust CLI):** Enforces fail-closed validation on every answer (rejecting refusals, missing keys, out-of-range scores, and score/verdict contradictions; and verifying every code quote byte-for-byte in chat mode) while keeping `not_applicable` / `insufficient` unscored before showing you a verdict.

**Quick links:** [Quickstart](#quickstart) · [How It Works](#how-it-works) · [Two Review Modes](#two-review-modes) · [JSON Rulebook Example](#adr-json-standard-input) · [JSON Scorecard Example](#adr-scorecard-output) · [CLI Reference](#cli-reference) · [Cost & Safety](#cost--safety-boundaries) · [Artifacts](#private-artifacts--debugging) · [Development](#development--testing)

---

## How It Works

```mermaid
flowchart LR
  PR["GitHub PR (+ optional --local-dir)"] --> SNAP["1. Private Snapshot<br/>pinned SHAs + hashes"]
  SNAP --> PLAN["2. Free Cost Plan<br/>budget check before spend"]
  PLAN --> EXP["3. AI #1: Narrator<br/>compact explanation"]
  EXP --> DEC["4. AI #2: Decision Model<br/>POST /api/alpha/decisions"]
  DEC --> CHECK["5. Local Fact-Checker<br/>fail-closed validation"]
  CHECK --> OUT["6. Private Report<br/>evidence.md + JSON receipts"]
```

| Role | What it sees | What it produces | Why it is separate |
| --- | --- | --- | --- |
| **Narrator (AI #1 · Chat)** | Complete diff, test setup headers, static added-test list, explicit `--context-path` files | `explain.md` — plain description of behavior, test coverage, and limits | Forces claims into the open without grading itself |
| **Inspector (AI #2 · Decisions API)** | Untrusted explanation + visible code sources (`S1..SN`) + pinned rubric or ADR JSON standard | Calibrated `choice` probabilities & `score` (0–10) per criterion/ADR in one parallel call | Scores every rule cheaply (`$0` output tokens) without prose hallucinations |
| **Fact-Checker (Rust CLI)** | Raw Decisions answers (or chat JSON) + exact source excerpts | Validated `report.json`, `evidence.md`, and `adr-ratings.json` (or clean rejection) | Fails closed on refusals/contradictions and keeps N/A rules unscored |

> [!IMPORTANT]
> **Advisory source inspection only.** `final-review-bot` never executes your application or tests, never toggles feature flags, never posts PR comments, and never approves or merges pull requests. Workflows are strict JSON—not executable scripts.

---

## Quickstart

### Prerequisites

- **Rust `1.89+`** (`cargo`, `rustc`)
- **`gh`** (authenticated GitHub CLI), **`curl`**, GNU **`timeout`**, and **`sha256sum`**
- **`OPENROUTER_API_KEY`** in the environment (only required for live paid runs; `--dry-run` needs no API key)

### Build

```sh
cargo build --release --locked
./target/release/final-review-bot --help
```

### 1. Preview a review for free (`--dry-run`)

Builds the private source snapshot, packets, and **`cost-plan.json`** using unpaid GitHub reads and public OpenRouter pricing metadata. Cannot send paid model calls and returns `outcome: "planned"`.

```sh
./target/release/final-review-bot run --dry-run \
  --pr example-org/app#123 \
  --summary-model google/gemini-3.8-flash
```

### 2. Review a PR (or a multi-repo PR set)

```sh
# Single PR
./target/release/final-review-bot run \
  --pr example-org/app#123 \
  --summary-model google/gemini-3.8-flash

# Multi-repo PR set with repo-scoped context files
./target/release/final-review-bot run \
  --pr example-org/frontend#123 \
  --pr example-org/backend#456 \
  --context-path 'example-org/frontend::e2e/fixtures/flags.ts' \
  --summary-model google/gemini-3.8-flash
```

### 3. Check an uncommitted local fix before pushing (`--local-dir`)

Overlay dirty tracked edits and untracked files from a local checkout onto a pinned PR head without making throwaway commits:

```sh
./target/release/final-review-bot run \
  --pr example-org/app#123 \
  --expect-head <40-char-pr-head-sha> \
  --local-dir /path/to/local/checkout \
  --summary-model google/gemini-3.8-flash
```

- Verifies the local checkout's `HEAD` matches the pinned PR head SHA and contains its merge-base commit before building the snapshot.
- In a multi-repo PR set, scope each overlay with `--local-dir 'example-org/frontend=/path/to/checkout'`.
- Overlaid lines are stamped `local-working-tree` and rendered in `evidence.md` with exact line numbers labeled `(uncommitted local overlay)`.
- Rejected by `eval`.

### 4. Grade against a full multi-ADR JSON standard (`--standard`)

Evaluate a PR against every ADR in a policy repository in **one** Decisions API call:

```sh
./target/release/final-review-bot run \
  --workflow workflows/adr-standard.json \
  --standard /path/to/policies/standards/adrs.json \
  --pr example-org/app#123 \
  --summary-model google/gemini-3.8-flash
```

> [!NOTE]
> **Where Dutchie's Loyalty & Marketing ADR standard lives (for now):** [`GetDutchie/loyalty-marketing-policies/standards/adrs.json`](https://github.com/GetDutchie/loyalty-marketing-policies/blob/main/standards/adrs.json) (private repository), regenerated from its ADRs via `python3 standards/build_standard.py`. The CLI does not auto-fetch or discover private standards—check out that repository at `main` and pass `--standard <checkout>/standards/adrs.json`.

---

## Two Review Modes

| | Mode 1 · Single Rubric (Default) | Mode 2 · Multi-ADR JSON Standard |
| --- | --- | --- |
| **Workflow file** | `workflows/final-review.json` | `workflows/adr-standard.json` |
| **Required flag** | *(none — bundled default)* | `--standard <path/to/adrs.json>` |
| **Judge task kind** | `judge` | `adr_judge` |
| **What it checks** | 1 pinned Markdown rubric (default: ADR 0002 feature-flag E2E verification, 4 criteria) | Every ADR in the JSON standard (up to 64 ADRs) in one parallel Decisions API call |
| **Judge API & default model** | `POST /api/alpha/decisions` · `google/gemini-decision-1` (drop-in switchable to `typesafe/jev-1.14` or `"api": "chat"`) | `POST /api/alpha/decisions` · `google/gemini-decision-1` (drop-in switchable to `typesafe/jev-1.14` or `"api": "chat"`) |
| **Judge packet contents** | Focused browser/flag/shared-state excerpts + explicit `--context-path` + explanation | Complete diff + PR description (`author_claim`) + explicit `--context-path` + explanation |
| **Explain output limit** | 6,000 tokens (Decisions output tokens are `$0`) | 6,000 tokens (Decisions output tokens are `$0`) |
| **Typical budget flag** | Default `$0.49` (typical estimate `~$0.03–$0.06`) | Default `$0.49` (typical estimate `~$0.04–$0.07`; `--budget-usd 1.00` still supported) |
| **Outputs** | `evidence.md`, `report.json`, `events.jsonl`, receipts | All of the above **plus** `adr-hints.json` and `adr-ratings.json` |

Inspect the bundled default workflow at any time without credentials:

```sh
./target/release/final-review-bot workflow
```

---

## ADR JSON Standard (Input)

One schema-validated JSON file (`schema_version: 1`, `deny_unknown_fields`) defines every ADR for `workflows/adr-standard.json`. Keep private team standards outside this public repository.

```json
{
  "schema_version": 1,
  "id": "example-team-adrs",
  "title": "Example Engineering Standards",
  "source": {
    "repo": "example-org/policies",
    "ref": "main",
    "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  },
  "adrs": [
    {
      "id": "0002",
      "slug": "explicit-flag-e2e",
      "title": "Explicitly mock feature flags in E2E tests",
      "category": "testing",
      "status": "accepted",
      "declared_repos": ["example-org/frontend"],
      "source_path": "adrs/0002-explicit-flag-e2e.md",
      "source_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "applicability": {
        "target_repos": ["example-org/frontend"],
        "artifact_types": ["pull_request"],
        "file_globs": ["apps/web/**/*.ts", "apps/web/**/*.tsx"],
        "content_signals": ["useFeatureFlag", "featureFlags"],
        "applies_when": [
          "PR adds or modifies behavior behind a feature flag"
        ],
        "not_applicable_when": [
          "PR only deletes a retired flag that is already 100% rolled out"
        ]
      },
      "judging": {
        "pass_score": 8,
        "evidence_sources": ["diff", "context"],
        "blocking": true
      },
      "requirements": [
        "Browser E2E test explicitly enables the feature flag (true).",
        "Untouched page stays clean with Save disabled and safe navigation.",
        "Explicit flag-off (false) test covers legacy behavior when relevant."
      ],
      "pass_criteria": "All applicable checks are backed by exact code quotes.",
      "fail_criteria": "Only unit mocks exist or a required E2E check is missing."
    }
  ]
}
```

### How hybrid applicability works

1. **Deterministic local hints (`adr-hints.json`):** Before calling the decision model, the CLI evaluates structural filters locally: `artifact_types` must include `"pull_request"`, `target_repos` must match, a changed path must match `file_globs` (`*`, `**`, `?`), and when `content_signals` are present, at least one must appear in the diff or PR description.
2. **Authoritative decision verdict:** The decision model receives both the local hints and every ADR's full text (`applies_when`, plus optional `not_applicable_when` when an ADR has non-obvious carve-outs or exceptions). It can override a structural hint for semantic reasons (such as *"new business logic"*), and every entry in `adr-ratings.json` records `hint`, `hint_overridden`, and calibrated probabilities.

### Per-ADR `judging` controls

| Field | Type | Meaning |
| --- | --- | --- |
| `pass_score` | `number \| null` | Optional per-ADR override of the workflow's default `pass_score` (0–10). |
| `evidence_sources` | `string[]` | Where passing quotes must come from: `"diff"`, `"pr_description"` (`author_claim`), and/or `"context"`. |
| `blocking` | `boolean` | When `false`, a failing ADR is still rated and reported in `adr-ratings.json`, but will **not** fail the overall run. |

---

## ADR Scorecard (Output)

Multi-ADR runs write a separate `0600` **`adr-ratings.json`** file containing a summary plus **one record per ADR in the standard** (so `not_applicable` ADRs are always accounted for):

```json
{
  "schema_version": 1,
  "judge_model": "google/gemini-decision-1",
  "pass_score": 8,
  "summary": {
    "total": 3,
    "applicable": 2,
    "not_applicable": 1,
    "pass": 1,
    "fail": 1,
    "blocking_fail": 1,
    "insufficient": 0,
    "rated": 2,
    "mean_rating": 5.5,
    "hint_overrides": 0,
    "applicable_ids": ["0001", "0002"],
    "not_applicable_ids": ["0003"]
  },
  "adrs": [
    {
      "id": "0001",
      "status": "pass",
      "rating": 9,
      "applicability": "Applicable per google/gemini-decision-1 (pass (p=0.98; conf=0.98)); hint: repository, artifact type",
      "reason": "Decision (google/gemini-decision-1): pass (p=0.98; conf=0.98); score 9/10 (expected 9.41, conf=0.66).",
      "evidence": []
    },
    {
      "id": "0002",
      "status": "fail",
      "rating": 2,
      "applicability": "Applicable per google/gemini-decision-1 (fail (p=0.91; conf=0.91)); hint: repository, artifact type, file glob apps/web/**/*.ts",
      "reason": "Decision (google/gemini-decision-1): fail (p=0.91; conf=0.91); score 2/10 (expected 2.15, conf=0.74).",
      "evidence": []
    },
    {
      "id": "0003",
      "status": "not_applicable",
      "rating": null,
      "applicability": "Not applicable per google/gemini-decision-1 (not_applicable (p=0.99; conf=0.99)); hint: no changed file matches the ADR file globs",
      "reason": "Decision (google/gemini-decision-1): not_applicable (p=0.99; conf=0.99); not scored.",
      "evidence": []
    }
  ]
}
```

### Local validation enforced before accepting any verdict

- **Fail-closed Decisions API validation (`api: "decisions"`, default):** Every expected question key must be present with the exact expected answer type (`choice` or `score`). Any provider `refusal`, missing key, unknown choice, or out-of-range score fails closed with exit code `2`. Any missing criterion overrides an overall pass, and any `pass` choice whose score falls below `pass_score` is downgraded to `fail`.
- **Exact quote verification (`api: "chat"`, optional):** In custom chat-judge workflows, every quote in `evidence[]` must be an exact contiguous 12–3,000 character substring copied strictly from its cited visible source ID (`S1..SN`)—never invented and never copied from `explanation_untrusted`.
- **Clean `not_applicable` / `insufficient` scoring:** `rating` **must** be `null` for `not_applicable` and `insufficient`, and both are excluded from `mean_rating` so irrelevant rules never inflate or penalize the score.
- **Fail closed, never retry:** Any refusal, schema error, broken quote, or inconsistent response rejects immediately with exit code `2`—no silent paid retries.

---

## CLI Reference

### Commands

```sh
final-review-bot run [--pr OWNER/REPO#N ...] [options]
final-review-bot eval --cases PRIVATE.json [options]
final-review-bot workflow
```

Without `--pr`, `run` discovers only the current Git checkout's PR via `gh pr view`.

### Options

| Flag | Description |
| --- | --- |
| `--pr OWNER/REPO#N` | Pull request to review (repeatable for multi-repo PR sets). |
| `--expect-head SHA` | Pin expected 40-char head SHA for each `--pr` in the same order; fails before spend on mismatch. |
| `--context-path [OWNER/REPO::]PATH` | Include an unchanged pinned file completely (repeatable). Prefix `OWNER/REPO::` in multi-repo sets. |
| `--local-dir [OWNER/REPO=]PATH` | Overlay uncommitted/untracked local edits onto a PR head (`run` only; rejected by `eval`). |
| `--workflow FILE` | Alternate schema-v2 JSON workflow (e.g., `workflows/adr-standard.json`). |
| `--standard FILE` | Private ADR JSON standard (`schema_version: 1`); required by `adr_judge` workflows and rejected elsewhere. |
| `--summary-model PROVIDER/MODEL` | Explanation model override. Precedence: `--summary-model` → `FINAL_REVIEW_MODEL` → `PI_MODEL` (only when `PI_PROVIDER=openrouter`). No silent substitution. |
| `--budget-usd AMOUNT` | Estimated reservation ceiling (default `$0.49`, max `$1.00`). |
| `--max-calls N` | Maximum paid model calls (default `2` per case). |
| `--timeout-seconds N` | Per-request timeout in seconds (`30`–`1800`, default `300`). |
| `--out-dir NEW_DIRECTORY` | Private output directory (must not already exist). |
| `--dry-run` | Build packets and `cost-plan.json` without any paid model calls or OpenRouter key. |

### Exit Codes

| Exit | Meaning |
| --- | --- |
| **`0`** | Review passed, `not_applicable`, or `--dry-run` `planned` (for `eval`: every expected verdict/range matched). |
| **`1`** | Accepted review **failed** (or `eval` mismatch). |
| **`2`** | Operational error, validation rejection, budget refusal, or incomplete response (no accepted verdict). |
| **`3`** | Accepted `insufficient` evidence verdict (key context omitted; no guessed pass). |

---

## Cost & Safety Boundaries

> [!WARNING]
> **Estimated admission is not a provider-enforced billing cap.** Token heuristics, changing model rates, or unknown router pricing can still cause actual spend to exceed the estimate. Never claim a measured bill from a `--dry-run`.

- **Whole-plan reservation:** Before the first paid call, the CLI estimates the full explanation + judge plan using `UTF-8 bytes / 3 + 512` input framing tokens, bounded max output tokens, eligible long-context price tiers (no assumed cache discounts), and a **25% safety margin**.
- **Exact Decisions catalog pricing:** Decisions models (`google/gemini-decision-1` at `$0.10/M` input, `typesafe/jev-1.14` at `$0.042/M` input, both `$0` output) are priced directly from OpenRouter's public `/api/v1/models?output_modalities=decisions` catalog (`assumed: false`). Legacy chat router workflows (`typesafe/jev-router`) conservatively assume **$10/M input + $30/M output + 25% margin** and log a warning.
- **No refunds & no automatic retries:** Reservations are never refunded if a call finishes cheaply; if actual spend exceeds the reservation or billing comes back unknown (`unpriced_calls > 0`), the bot halts before the next call and preserves all artifacts privately.
- **Low reasoning effort & exact HTTP-200 receipts:** Non-structured explanation calls send `reasoning: { effort: "low" }` so reasoning models do not burn their entire completion budget before emitting text. Every call writes `call-XX-receipt.json` (`prompt_tokens`, `completion_tokens`, `reasoning_tokens`, `reported_cost_usd`, and `upstream_cost_usd` when BYOK upstream cost is reported).
- **Credential & transport hygiene:** `OPENROUTER_API_KEY` is passed to `curl` via stdin (never argv or saved files), HTTPS is fixed with redirects disabled, response size/time are bounded, and current environment credential values are screened out of artifacts. (This is defense-in-depth, not a universal secret scanner or prompt-injection guarantee.)

---

## Private Artifacts & Debugging

Each run creates a fresh **`0700`** directory (default under `$HOME/.local/state/final-review-bot/`) with **`0600`** files:

| File | Contents |
| --- | --- |
| `evidence.md` | Human-readable findings, linked explanation claims, exact code quotes, GitHub permalinks (or `(uncommitted local overlay)` line numbers), rubric provenance, and gaps. |
| `report.json` | Validated outcome, cumulative token/cost meter (`unpriced_calls`), and structured task results. |
| `adr-ratings.json` & `adr-hints.json` | *(ADR-standard mode)* Local structural applicability hints and per-ADR JSON ratings report. |
| `events.jsonl` | Live-synced, sequenced event journal flushed as each stage and request completes. |
| `cost-plan.json` | Planned paid calls, public prices / Jev assumptions, and reservation math. |
| `explain.md` & `*-packet.json` | Compact explanation plus exact packets and full private omission manifests. |
| `evidence.json` | Complete pinned snapshot with revisions and SHA-256 hashes. |
| `call-XX-{request,receipt}.json` | Per-call request metadata, returned model, token breakdown, and reported cost. |

### Handy commands

```sh
# Watch a live run in real time (no raw prompts or auth headers are logged)
tail -f "$RUN_DIR/events.jsonl"

# Re-plan an existing private snapshot without re-fetching GitHub (no paid calls)
cargo run --locked --example plan_snapshot -- \
  "$HOME/private/evidence.json" "$HOME/private/new-plan" google/gemini-3.8-flash

# Render a new evidence.md from a saved run offline (refuses to overwrite)
cargo run --locked --example render_evidence -- "$HOME/private/existing-run"
```

---

## Evaluation (`eval`)

Run 2–12 private evaluation cases (single-rubric workflows only; ADR-standard workflows and `--local-dir` are rejected by `eval`):

```sh
./target/release/final-review-bot eval \
  --cases "$HOME/private/cases.json" \
  --summary-model google/gemini-3.8-flash \
  --dry-run
```

Case files use `version: 1` with `id`, `prs`, immutable `heads`, optional `context_paths`, `expected` verdict, and optional `min_score`/`max_score`. Expected labels stay local and are never sent to models. Dry-run eval reports `all_planned` with `all_matched: null`.

---

## Development & Testing

All automated tests run **100% offline** using synthetic GitHub/OpenRouter fakes—no real credentials, private PR source, or paid API calls.

```sh
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --examples
cargo build --locked
python3 -m unittest discover -s tests -v
cargo build --release --locked
```

> **Public repository boundary:** Never commit real PR diffs, private ADR text, credentials, private evaluation cases, or raw run artifacts to this repository.

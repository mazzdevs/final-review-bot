use final_review_bot::adr::Standard;
use final_review_bot::evidence::{parse_local_dir, parse_pr, Evidence, PrRef};
use final_review_bot::model::{summary_model, Router};
use final_review_bot::workflow::{self, RunReport, Verdict, Workflow};
use final_review_bot::{digest, gh, private_dir, read_bounded, save, save_json, valid_sha, Result};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};

const HELP:&str="final-review-bot 0.1.0\n\n  run [--pr OWNER/REPO#N ...] [options]\n  eval --cases PRIVATE.json [options]\n  workflow                         print the bundled JSON workflow\n\nOptions:\n  --workflow FILE                  alternate JSON workflow\n  --standard FILE                  private ADR standard JSON; required by adr_judge workflows\n  --summary-model PROVIDER/MODEL    otherwise FINAL_REVIEW_MODEL, then PI_MODEL\n                                   (PI_MODEL requires PI_PROVIDER=openrouter)\n  --context-path [OWNER/REPO::]PATH extra pinned repo file, repeatable\n  --local-dir [OWNER/REPO=]PATH    overlay uncommitted local worktree on PR head\n  --expect-head SHA                one pinned head per --pr, in the same order\n  --out-dir NEW_DIRECTORY          private, must not exist\n  --max-calls N                    maximum paid calls (normally two per case)\n  --budget-usd AMOUNT              estimated reservation budget, at most $1.00\n                                   (default $0.49); NOT a guaranteed billing cap\n  --dry-run                       build packets/cost plan; no paid calls or key needed\n  --timeout-seconds N              30–1800 per model request (default 300)\n\nRequires installed gh, curl, timeout and sha256sum; OPENROUTER_API_KEY and\nGitHub authentication via gh (GH_TOKEN/GITHUB_TOKEN in Flux). Reads GitHub,\nnever writes PRs/flags or executes reviewed code. Artifacts are private.\nRun exits: 0 pass/not-applicable, 1 failed review, 2 operational/incomplete,\n3 insufficient evidence. Eval exits 0 only when every expected label matches.\n";

#[derive(Default)]
struct Options {
    command: String,
    prs: Vec<String>,
    heads: Vec<String>,
    contexts: Vec<String>,
    local_dirs: Vec<String>,
    workflow: Option<PathBuf>,
    standard: Option<PathBuf>,
    cases: Option<PathBuf>,
    out: Option<PathBuf>,
    model: Option<String>,
    dry_run: bool,
    max_calls: Option<usize>,
    budget: Option<f64>,
    timeout_seconds: Option<u64>,
}
fn options(args: Vec<String>) -> Result<Options> {
    let mut iter = args.into_iter();
    let mut out = Options {
        command: iter.next().ok_or("missing command")?,
        ..Options::default()
    };
    if !["run", "eval"].contains(&out.command.as_str()) {
        return Err("unknown command; use --help".into());
    }
    while let Some(flag) = iter.next() {
        if flag == "--dry-run" {
            if out.dry_run {
                return Err("duplicate --dry-run".into());
            }
            out.dry_run = true;
            continue;
        }
        let value = iter.next().ok_or("option requires a value")?;
        match flag.as_str() {
            "--pr" => out.prs.push(value),
            "--expect-head" => out.heads.push(value),
            "--context-path" => out.contexts.push(value),
            "--local-dir" => out.local_dirs.push(value),
            "--workflow" => {
                if out.workflow.replace(value.into()).is_some() {
                    return Err("duplicate --workflow".into());
                }
            }
            "--standard" => {
                if out.standard.replace(value.into()).is_some() {
                    return Err("duplicate --standard".into());
                }
            }
            "--cases" => {
                if out.cases.replace(value.into()).is_some() {
                    return Err("duplicate --cases".into());
                }
            }
            "--out-dir" => {
                if out.out.replace(value.into()).is_some() {
                    return Err("duplicate --out-dir".into());
                }
            }
            "--summary-model" => {
                if out.model.replace(value).is_some() {
                    return Err("duplicate --summary-model".into());
                }
            }
            "--max-calls" => {
                if out
                    .max_calls
                    .replace(value.parse().map_err(|_| "invalid call limit")?)
                    .is_some()
                {
                    return Err("duplicate --max-calls".into());
                }
            }
            "--timeout-seconds" => {
                if out
                    .timeout_seconds
                    .replace(value.parse().map_err(|_| "invalid request timeout")?)
                    .is_some()
                {
                    return Err("duplicate --timeout-seconds".into());
                }
            }
            "--budget-usd" => {
                if out
                    .budget
                    .replace(value.parse().map_err(|_| "invalid spending target")?)
                    .is_some()
                {
                    return Err("duplicate --budget-usd".into());
                }
            }
            _ => return Err("unknown option; use --help".into()),
        }
    }
    if out
        .timeout_seconds
        .is_some_and(|n| !(30..=1800).contains(&n))
    {
        return Err("--timeout-seconds must be 30–1800".into());
    }
    if out
        .budget
        .is_some_and(|n| !n.is_finite() || n <= 0.0 || n > final_review_bot::cost::MAX_BUDGET)
    {
        return Err("--budget-usd must be positive and at most $1.00".into());
    }
    if out.command == "eval"
        && (out.cases.is_none()
            || !out.prs.is_empty()
            || !out.heads.is_empty()
            || !out.contexts.is_empty()
            || !out.local_dirs.is_empty())
    {
        return Err("eval requires --cases; PRs/heads/context belong in each case".into());
    }
    if out.command == "eval" && out.standard.is_some() {
        return Err("--standard is not supported by eval".into());
    }
    if out.command == "run" && out.cases.is_some() {
        return Err("--cases is only valid for eval".into());
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    version: u8,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    prs: Vec<String>,
    heads: Vec<String>,
    #[serde(default)]
    context_paths: Vec<String>,
    expected: Verdict,
    min_score: Option<u8>,
    max_score: Option<u8>,
}
fn validate_refs(prs: &[String], heads: &[String]) -> Result<Vec<PrRef>> {
    if prs.is_empty()
        || prs.len() > 10
        || (!heads.is_empty() && heads.len() != prs.len())
        || heads.iter().any(|h| !valid_sha(h))
    {
        return Err("provide 1–10 PRs and, if pinning, exactly one immutable head per PR".into());
    }
    let parsed: Vec<_> = prs.iter().map(|s| parse_pr(s)).collect::<Result<_>>()?;
    for (i, p) in parsed.iter().enumerate() {
        if parsed[..i].contains(p) {
            return Err("duplicate PR reference".into());
        }
    }
    Ok(parsed)
}
fn default_directory() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or("HOME is required for private artifacts")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "system clock error")?
        .as_nanos();
    Ok(PathBuf::from(home)
        .join(".local/state/final-review-bot")
        .join(format!("run-{stamp}-{}", std::process::id())))
}
struct PrInputs<'a> {
    standard: Option<&'a Standard>,
    refs: &'a [PrRef],
    heads: &'a [String],
    contexts: &'a [String],
    local_dirs: &'a [(Option<String>, PathBuf)],
}
fn run_one(
    flow: &Workflow,
    inputs: PrInputs<'_>,
    model: &str,
    dir: &Path,
    router: &mut Router,
) -> Result<RunReport> {
    router.event(
        "snapshot_started",
        json!({"prs":inputs.refs,"context_paths":inputs.contexts,"local_overlay":!inputs.local_dirs.is_empty(),"artifact_directory":dir}),
    )?;
    let evidence = Evidence::snapshot_with_local(inputs.refs, inputs.contexts, inputs.local_dirs)?;
    router.event("snapshot_completed",json!({"prs":evidence.prs,"sources":evidence.sources.len(),"source_bytes":evidence.sources.iter().map(|s|s.content.len()).sum::<usize>()}))?;
    if !inputs.heads.is_empty()
        && evidence
            .prs
            .iter()
            .zip(inputs.heads)
            .any(|(pr, head)| pr.head != *head)
    {
        return Err("PR head differs from expected immutable evaluation head".into());
    }
    save_json(&dir.join("evidence.json"), &evidence)?;
    let report = workflow::execute(flow, &evidence, model, dir, router, inputs.standard);
    save_json(
        &dir.join("report.json"),
        &json!({"report":report,"meter_cumulative":router.meter,"spending_target_is_not_a_billing_cap":true}),
    )?;
    let rendered = final_review_bot::report::existing(dir)?;
    router.event("evidence_report_written",json!({"path":rendered,"outcome":report.outcome,"accepted_judges":report.tasks.iter().filter(|t|t.grade.is_some()).count()}))?;
    Ok(report)
}
fn manifest(dir: &Path, workflow_json: &str) -> Result<()> {
    let executable = std::env::current_exe().map_err(|_| "cannot locate tool executable")?;
    let binary = std::fs::read(executable).map_err(|_| "cannot hash tool executable")?;
    save_json(
        &dir.join("manifest.json"),
        &json!({
            "tool_version": env!("CARGO_PKG_VERSION"),
            "executable_sha256": digest(&binary)?,
            "workflow_sha256": digest(workflow_json.as_bytes())?,
            "started_unix_seconds": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "system clock error")?.as_secs()
        }),
    )?;
    save(&dir.join("workflow.json"), workflow_json.as_bytes())
}
fn invoke(opts: Options) -> Result<i32> {
    let text = match &opts.workflow {
        Some(path) => read_bounded(path, 256 * 1024)?,
        None => workflow::DEFAULT.into(),
    };
    let flow = Workflow::parse(&text)?;
    if flow.uses_adr_standard() != opts.standard.is_some() {
        return Err("--standard is required by, and only valid for, an adr_judge workflow".into());
    }
    let standard = opts.standard.as_deref().map(Standard::load).transpose()?;
    let model = summary_model(opts.model.as_deref())?;
    let mut router = Router::from_env(
        opts.max_calls.unwrap_or(if opts.command == "eval" {
            24
        } else {
            flow.tasks.len()
        }),
        opts.budget
            .unwrap_or(final_review_bot::cost::DEFAULT_BUDGET),
        opts.timeout_seconds.unwrap_or(300),
        opts.dry_run,
    )?;
    let dir = opts.out.clone().map(Ok).unwrap_or_else(default_directory)?;
    if opts.command == "run" {
        let prs = if opts.prs.is_empty() {
            let value: serde_json::Value =
                serde_json::from_str(&gh(&["pr", "view", "--json", "url"])?)
                    .map_err(|_| "could not discover current-checkout PR; pass --pr")?;
            vec![value["url"]
                .as_str()
                .ok_or("current PR has no URL")?
                .to_owned()]
        } else {
            opts.prs.clone()
        };
        let refs = validate_refs(&prs, &opts.heads)?;
        let local_dirs: Vec<_> = opts
            .local_dirs
            .iter()
            .map(|s| parse_local_dir(s))
            .collect::<Result<_>>()?;
        private_dir(&dir)?;
        router.start_journal(&dir)?;
        manifest(&dir, &text)?;
        match run_one(
            &flow,
            PrInputs {
                standard: standard.as_ref(),
                refs: &refs,
                heads: &opts.heads,
                contexts: &opts.contexts,
                local_dirs: &local_dirs,
            },
            &model,
            &dir,
            &mut router,
        ) {
            Ok(report) => {
                router.event(
                    "run_completed",
                    json!({"outcome":report.outcome,"error":report.error,"meter":router.meter}),
                )?;
                println!(
                    "{}",
                    json!({"outcome":report.outcome,"artifacts":dir,"events":dir.join("events.jsonl"),"evidence_report":dir.join("evidence.md"),"adr_ratings":dir.join("adr-ratings.json").is_file().then(|| dir.join("adr-ratings.json")),"dry_run":opts.dry_run,"estimated_cost_usd":report.estimated_cost_usd,"model_calls":router.meter.calls,"reported_cost_usd":router.meter.reported_cost_usd,"unpriced_calls":router.meter.unpriced_calls})
                );
                Ok(match report.outcome.as_str() {
                    "pass" | "not_applicable" | "planned" => 0,
                    "fail" => 1,
                    "insufficient" => 3,
                    _ => 2,
                })
            }
            Err(error) => {
                router.event("run_failed", json!({"error":error,"meter":router.meter}))?;
                save_json(
                    &dir.join("error.json"),
                    &json!({"error":error,"meter":router.meter}),
                )?;
                Err(format!("{error}; private artifacts: {}", dir.display()))
            }
        }
    } else {
        let cases: Cases = serde_json::from_str(&read_bounded(
            opts.cases.as_ref().ok_or("missing cases")?,
            256 * 1024,
        )?)
        .map_err(|_| "invalid eval case JSON/schema")?;
        if cases.version != 1 || cases.cases.len() < 2 || cases.cases.len() > 12 {
            return Err("eval requires version 1 and 2–12 cases".into());
        }
        let mut seen = std::collections::HashSet::new();
        for case in &cases.cases {
            if case.id.is_empty()
                || case.id.len() > 64
                || !case
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !seen.insert(&case.id)
                || case.heads.len() != case.prs.len()
                || case.min_score.is_some_and(|s| s > 10)
                || case.max_score.is_some_and(|s| s > 10)
                || matches!(
                    case.expected,
                    Verdict::Insufficient | Verdict::NotApplicable
                ) && (case.min_score.is_some() || case.max_score.is_some())
                || case
                    .min_score
                    .zip(case.max_score)
                    .is_some_and(|(a, b)| a > b)
            {
                return Err("invalid eval ID, head pins or expected score range".into());
            }
            validate_refs(&case.prs, &case.heads)?;
        }
        private_dir(&dir)?;
        router.start_journal(&dir)?;
        manifest(&dir, &text)?;
        let mut outcomes = Vec::new();
        let mut all_match = true;
        for case in cases.cases {
            let subdir = dir.join(&case.id);
            private_dir(&subdir)?;
            router.event(
                "case_started",
                json!({"case":case.id,"artifact_directory":subdir}),
            )?;
            let refs = validate_refs(&case.prs, &case.heads)?;
            match run_one(
                &flow,
                PrInputs {
                    standard: None,
                    refs: &refs,
                    heads: &case.heads,
                    contexts: &case.context_paths,
                    local_dirs: &[],
                },
                &model,
                &subdir,
                &mut router,
            ) {
                Ok(report) => {
                    let grades: Vec<_> = report
                        .tasks
                        .iter()
                        .filter_map(|t| t.grade.as_ref())
                        .collect();
                    let matched = report.error.is_none()
                        && (opts.dry_run && report.outcome == "planned"
                            || !grades.is_empty()
                                && grades.iter().all(|grade| {
                                    grade.verdict == case.expected
                                        && case
                                            .min_score
                                            .is_none_or(|min| grade.score.is_some_and(|s| s >= min))
                                        && case
                                            .max_score
                                            .is_none_or(|max| grade.score.is_some_and(|s| s <= max))
                                }));
                    all_match &= matched;
                    router.event("case_completed",json!({"case":case.id,"outcome":report.outcome,"error":report.error,"dry_run":opts.dry_run}))?;
                    outcomes.push(json!({"case":case.id,"expected":case.expected,"actual":report.outcome,"matched":if opts.dry_run { None } else { Some(matched) },"error":report.error,"grades":grades}));
                    if report.error.is_some() {
                        break;
                    }
                }
                Err(error) => {
                    router.event("case_failed", json!({"case":case.id,"error":error}))?;
                    save_json(&subdir.join("error.json"), &json!({"error":error}))?;
                    outcomes.push(json!({"case":case.id,"matched":false,"error":error}));
                    all_match = false;
                    break;
                }
            }
        }
        let report = json!({"all_matched":if opts.dry_run { None } else { Some(all_match) },"all_planned":if opts.dry_run { Some(all_match) } else { None },"dry_run":opts.dry_run,"cases":outcomes,"meter":router.meter,"budget_is_estimate_not_billing_cap":true});
        save_json(&dir.join("eval.json"), &report)?;
        final_review_bot::report::eval_index(&dir, &outcomes)?;
        router.event("run_completed",json!({"evaluation":true,"dry_run":opts.dry_run,"all_matched":if opts.dry_run {None}else{Some(all_match)},"meter":router.meter}))?;
        println!(
            "{}",
            json!({"all_matched":if opts.dry_run { None } else { Some(all_match) },"all_planned":if opts.dry_run { Some(all_match) } else { None },"artifacts":dir,"model_calls":router.meter.calls,"reported_cost_usd":router.meter.reported_cost_usd,"unpriced_calls":router.meter.unpriced_calls})
        );
        Ok(if all_match { 0 } else { 1 })
    }
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty()
        || args == ["--help"]
        || args == ["-h"]
        || args == ["run", "--help"]
        || args == ["eval", "--help"]
    {
        print!("{HELP}");
        return;
    }
    if args == ["--version"] {
        println!("final-review-bot {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args == ["workflow"] {
        println!("{}", workflow::DEFAULT);
        return;
    }
    match options(args).and_then(invoke) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("final-review-bot: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_options_before_work() {
        for args in [
            vec!["oops"],
            vec!["run", "--wat", "x"],
            vec!["eval"],
            vec!["run", "--min-lines", "0"],
            vec!["run", "--max-calls", "x"],
            vec!["run", "--out-dir", "a", "--out-dir", "b"],
        ] {
            assert!(options(args.into_iter().map(String::from).collect()).is_err());
        }
    }
    #[test]
    fn pins_and_duplicate_refs() {
        assert!(validate_refs(&["o/r#1".into()], &["main".into()]).is_err());
        assert!(validate_refs(&["o/r#1".into(), "o/r#1".into()], &[]).is_err());
        assert!(validate_refs(&["o/r#1".into()], &["a".repeat(40)]).is_ok());
    }
}

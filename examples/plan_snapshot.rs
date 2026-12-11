use final_review_bot::{
    cost, digest,
    evidence::Evidence,
    model::Router,
    private_dir, read_bounded, save_json,
    workflow::{self, Workflow},
    Result,
};
use serde_json::json;
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        return Err(
            "usage: plan_snapshot PRIVATE_EVIDENCE.json NEW_PRIVATE_DIRECTORY PROVIDER/MODEL"
                .into(),
        );
    }
    let evidence: Evidence =
        serde_json::from_str(&read_bounded(Path::new(&args[0]), 8 * 1024 * 1024)?)
            .map_err(|_| "invalid snapshot JSON")?;
    for source in &evidence.sources {
        if digest(source.content.as_bytes())? != source.sha256 {
            return Err("snapshot source hash mismatch".into());
        }
    }
    let directory = Path::new(&args[1]);
    private_dir(directory)?;
    let flow = Workflow::parse(workflow::DEFAULT)?;
    let mut router = Router::from_env(flow.tasks.len(), cost::DEFAULT_BUDGET, 300, true)?;
    router.start_journal(directory)?;
    let report = workflow::execute(&flow, &evidence, &args[2], directory, &mut router, None);
    save_json(
        &directory.join("report.json"),
        &json!({"report":report,"meter":router.meter,"snapshot_replay":true,"paid_calls_disabled":true}),
    )?;
    final_review_bot::report::existing(directory)?;
    router.event("run_completed",json!({"snapshot_replay":true,"outcome":report.outcome,"error":report.error,"meter":router.meter}))?;
    println!(
        "{}",
        json!({"outcome":report.outcome,"error":report.error,"artifacts":directory,"model_calls":router.meter.calls})
    );
    if report.error.is_some() {
        return Err("unpaid planning incomplete; inspect private report".into());
    }
    Ok(())
}

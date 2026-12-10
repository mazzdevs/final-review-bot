use final_review_bot::Result;
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 1 {
        return Err(
            "usage: render_evidence PRIVATE_RUN_DIRECTORY (evidence.md must not already exist)"
                .into(),
        );
    }
    let path = final_review_bot::report::existing(Path::new(&args[0]))?;
    println!("{}", path.display());
    Ok(())
}

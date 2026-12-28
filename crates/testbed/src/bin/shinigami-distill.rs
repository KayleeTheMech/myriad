//! `shinigami-distill <shinigami-dir> <wikipedia-dir> <out-dir>`, see `testbed::shinigami`.
//!
//! Writes `transphobic.txt` and `trans-friendly.txt` to `<out-dir>` and prints counts only.

use std::path::Path;
use std::process::ExitCode;

use testbed::shinigami;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [shinigami_dir, wikipedia_dir, out_dir] = args.as_slice() else {
        eprintln!("usage: shinigami-distill <shinigami-dir> <wikipedia-dir> <out-dir>");
        return ExitCode::from(2);
    };
    match run(shinigami_dir, wikipedia_dir, out_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("shinigami-distill: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(shinigami_dir: &str, wikipedia_dir: &str, out_dir: &str) -> Result<(), String> {
    let distilled = shinigami::distill(Path::new(shinigami_dir), Path::new(wikipedia_dir))?;
    let out = Path::new(out_dir);
    std::fs::create_dir_all(out).map_err(|err| format!("creating {out_dir}: {err}"))?;
    shinigami::write_list(&out.join("transphobic.txt"), &distilled.transphobic)?;
    shinigami::write_list(&out.join("trans-friendly.txt"), &distilled.trans_friendly)?;
    for lang in &distilled.languages {
        println!(
            "{}: {} articles, {} transphobic, {} trans-friendly",
            lang.lang, lang.articles, lang.transphobic, lang.trans_friendly
        );
    }
    println!(
        "distinct Shinigami ids: {} transphobic, {} trans-friendly",
        distilled.transphobic_ids.len(),
        distilled.trans_friendly_ids.len()
    );
    println!(
        "served pages written: {} transphobic, {} trans-friendly",
        distilled.transphobic.len(),
        distilled.trans_friendly.len()
    );
    Ok(())
}

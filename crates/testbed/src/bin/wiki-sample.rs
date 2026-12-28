//! `wiki-sample <lang> <dump-dir> <out-dir> <main-entry>`, see `testbed::wiki_sample`.

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [lang, dump_dir, out_dir, main_entry] = args.as_slice() else {
        eprintln!("usage: wiki-sample <de|fr|en> <dump-dir> <out-dir> <main-entry>");
        return ExitCode::from(2);
    };
    match testbed::wiki_sample::sample(lang, Path::new(dump_dir), Path::new(out_dir), main_entry) {
        Ok(summary) => {
            println!(
                "{lang}: target {} articles, available {}, sampled {}",
                summary.target, summary.available, summary.sampled
            );
            if summary.sampled < summary.target {
                println!(
                    "{lang}: short by {}, all kept",
                    summary.target - summary.sampled
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("wiki-sample: {err}");
            ExitCode::FAILURE
        }
    }
}

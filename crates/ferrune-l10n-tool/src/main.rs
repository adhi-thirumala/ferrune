//! `update` brings the translation files up to date with the sources; `check` fails if they are
//! broken or behind.

use std::{path::Path, process::ExitCode};

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the crate is two folders deep in the workspace");
    let result = match std::env::args().nth(1).as_deref() {
        Some("update") => ferrune_l10n_tool::update(root),
        Some("check") => match ferrune_l10n_tool::check(root) {
            problems if problems.is_empty() => Ok(()),
            problems => Err(problems.join("\n")),
        },
        _ => Err("usage: ferrune-l10n-tool update | check".into()),
    };
    match result.and_then(|()| ferrune_l10n_tool::progress(root)) {
        Ok(languages) => {
            for (language, done, all) in languages {
                println!("{}: {done} of {all} messages translated", language.name());
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

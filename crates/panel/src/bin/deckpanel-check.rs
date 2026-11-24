//! `deckpanel-check <config.toml> --ha-url <url>`: run the panel's own config
//! check on the host. Prints one error per line (the error texts never contain
//! config text or secrets) or `config OK: N pages, M buttons`.
//! Exit codes: 0 valid, 1 invalid config or unreadable file, 2 usage error.

use std::process::ExitCode;

use deckd_panel_logic::config::check_panel_config;

const USAGE: &str = "usage: deckpanel-check <config.toml> --ha-url <url>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, flag, ha_url] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if flag != "--ha-url" {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("deckpanel-check: cannot read {path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    match check_panel_config(&bytes, ha_url) {
        Ok(cfg) => {
            let buttons: usize = cfg.pages.values().map(|p| p.buttons.len()).sum();
            println!("config OK: {} pages, {buttons} buttons", cfg.pages.len());
            ExitCode::SUCCESS
        }
        Err(errors) => {
            for e in errors {
                println!("{e}");
            }
            ExitCode::FAILURE
        }
    }
}

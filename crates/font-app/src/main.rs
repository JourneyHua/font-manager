#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod batch;
mod cli;
mod desktop;
mod input;
mod linkage;
mod preview;
mod replacement;
mod verification;
#[cfg(test)]
mod workflow_acceptance;

fn main() {
    // The elevated helper must never enter ordinary user-directory logging, including failures.
    match font_platform::handle_helper_args() {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
    }
    std::panic::set_hook(Box::new(|info| {
        let paths = font_core::AppPaths::discover();
        let _ = paths.ensure();
        let _ = std::fs::write(
            paths.root.join("crash.log"),
            format!("{info}\n{}", std::backtrace::Backtrace::force_capture()),
        );
    }));
    if let Err(error) = run() {
        eprintln!("{error:#}");
        let paths = font_core::AppPaths::discover();
        let _ = paths.ensure();
        let _ = std::fs::write(paths.root.join("startup-error.log"), format!("{error:#}"));
        std::process::exit(1);
    }
}
fn run() -> anyhow::Result<()> {
    if cli::run()? {
        return Ok(());
    }
    desktop::run()
}

//! `tl-dash --port 5188 --web dash/web/dist --runs examples/runs.json [--reports examples] [--trader DIR [--commands on]]`, with the data folder in `TRADING_LAB_DATA`.
use std::path::PathBuf;
use tl_dash::{live, server};

struct Args {
    port: u16,
    web: PathBuf,
    /// Which of the engine's runs are shown, and under what name.
    runs: Option<PathBuf>,
    /// The folder of the written reports.
    reports: Option<PathBuf>,
    /// The folder of a trader, to show its books, and whether it is given commands from the page.
    trader: Option<PathBuf>,
    commands: bool,
}

fn args() -> Result<Args, String> {
    let (mut port, mut web, mut runs, mut reports, mut trader, mut commands) = (5188, None, None, None, None, false);
    let mut it = std::env::args().skip(1);
    while let Some(name) = it.next() {
        let value = it.next().ok_or_else(|| format!("{name} needs a value"))?;
        match name.as_str() {
            "--port" => port = value.parse().map_err(|e| format!("--port {value}: {e}"))?,
            "--web" => web = Some(PathBuf::from(value)),
            "--runs" => runs = Some(PathBuf::from(value)),
            "--reports" => reports = Some(PathBuf::from(value)),
            "--trader" => trader = Some(PathBuf::from(value)),
            "--commands" if value == "on" || value == "off" => commands = value == "on",
            other => return Err(format!("unknown setting {other}; known: --port, --web, --runs, --reports, --trader, --commands on|off")),
        }
    }
    Ok(Args { port, web: web.ok_or("--web is missing: the folder of the built pages")?, runs, reports, trader, commands })
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<(), String> {
    let Args { port, web, runs, reports, trader, commands } = args()?;
    if !web.join("index.html").exists() {
        return Err(format!("{}: no pages there; build them with `npm ci && npm run build` in dash/web", web.display()));
    }
    let runs = runs.map(|f| tl_dash::runs::read(&f)).transpose()?.unwrap_or_default();
    let data = PathBuf::from(std::env::var("TRADING_LAB_DATA").map_err(|_| "TRADING_LAB_DATA is not set")?);
    let lab = server::Lab {
        reports: tl_dash::reports::Reports::open(reports.as_deref())?,
        backtests: tl_dash::trades::Backtests::open(&data, runs),
        trader: trader.map(|folder| live::Trader { folder, commands }),
        charts: tl_dash::candles::Charts::open(data),
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| format!("port {port}: {e}"))?;
    eprintln!("dashboard on http://127.0.0.1:{port}");
    axum::serve(listener, server::router(lab, &web)).await.map_err(|e| e.to_string())
}

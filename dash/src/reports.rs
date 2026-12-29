//! The written reports: Markdown files under one folder, and the pictures beside them. The folder `strategies` in it holds
//! one page for each strategy: `# title`, then `Backtests: a, b` (their names in the list of trades), then what it does in plain words.
use crate::http::{Answer, Ask, Fail, Name};
use crate::server::Lab;
use crate::times::Unix;
use axum::extract::State;
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const STRATEGIES: &str = "strategies";
/// Files that hold what a study found; the others are its notes and lists.
const RESULTS: [&str; 3] = ["summary", "findings", "report"];

pub struct Reports {
    root: Option<PathBuf>,
}

#[derive(Serialize, Debug)]
pub struct Entry {
    path: String,
    title: String,
    /// Says what was found, rather than notes on the way.
    result: bool,
    changed: Unix,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Strategy {
    path: String,
    title: String,
    backtests: Vec<String>,
    /// Its first paragraph.
    about: String,
}

#[derive(Serialize)]
struct Text {
    path: String,
    text: String,
    changed: Unix,
}

/// The kinds of file that are given out.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Markdown,
    Picture(&'static str),
}

fn kind(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()? {
        "md" => Some(Kind::Markdown),
        "png" => Some(Kind::Picture("image/png")),
        "jpg" | "jpeg" => Some(Kind::Picture("image/jpeg")),
        _ => None,
    }
}

impl Reports {
    /// Without a folder there are no reports.
    pub fn open(root: Option<&Path>) -> Result<Reports, String> {
        let root = root.map(|r| r.canonicalize().map_err(|e| format!("{}: {e}", r.display()))).transpose()?;
        Ok(Reports { root })
    }

    /// A file under the folder, also after following links, and of a kind that is given out.
    fn find(&self, path: &str) -> Result<(PathBuf, Kind), Fail> {
        let missing = || Fail::Missing(format!("No report {path}."));
        let relative = Path::new(path);
        let hidden = |c: Component| !matches!(c, Component::Normal(n) if !n.as_encoded_bytes().starts_with(b"."));
        if relative.components().any(hidden) {
            return Err(missing());
        }
        let root = self.root.as_ref().ok_or_else(missing)?;
        let file = root.join(relative).canonicalize().map_err(|_| missing())?;
        let kind = kind(&file).filter(|_| file.starts_with(root)).ok_or_else(missing)?;
        Ok((file, kind))
    }

    fn list(&self) -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        let Some(root) = &self.root else { return Ok(out) };
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            for f in std::fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))? {
                let f = f.map_err(|e| e.to_string())?;
                let (path, is) = (f.path(), f.file_type().map_err(|e| e.to_string())?);
                if is.is_dir() && !f.file_name().as_encoded_bytes().starts_with(b".") {
                    folders.push(path);
                } else if is.is_file() && kind(&path) == Some(Kind::Markdown) {
                    let relative = path.strip_prefix(root).map_err(|e| e.to_string())?.to_string_lossy().into_owned();
                    if relative.starts_with(STRATEGIES) {
                        continue;
                    }
                    let name = path.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let result = RESULTS.iter().any(|r| name.starts_with(r));
                    out.push(Entry { title: title(&path)?.unwrap_or_else(|| relative.clone()), path: relative, result, changed: changed(&path)? });
                }
            }
        }
        out.sort_by(|a, b| b.changed.cmp(&a.changed).then_with(|| a.path.cmp(&b.path)));
        Ok(out)
    }

    fn strategies(&self) -> Result<Vec<Strategy>, String> {
        let Some(folder) = self.root.as_ref().map(|r| r.join(STRATEGIES)).filter(|f| f.is_dir()) else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for f in std::fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))? {
            let path = f.map_err(|e| e.to_string())?.path();
            if kind(&path) == Some(Kind::Markdown) {
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                out.push(strategy(&format!("{STRATEGIES}/{name}"), &text).ok_or_else(|| format!("{}: must begin with '# title' and 'Backtests: ...'", path.display()))?);
            }
        }
        out.sort_by(|a, b| a.title.cmp(&b.title));
        Ok(out)
    }
}

fn changed(path: &Path) -> Result<Unix, String> {
    let t = std::fs::metadata(path).and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Unix(t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)))
}

/// The first heading, looked for in the first lines.
fn title(path: &Path) -> Result<Option<String>, String> {
    let e = |e: std::io::Error| format!("{}: {e}", path.display());
    for line in BufReader::new(std::fs::File::open(path).map_err(e)?).split(b'\n').take(20) {
        let line = line.map_err(e)?;
        if let Some(t) = String::from_utf8_lossy(&line).strip_prefix("# ") {
            return Ok(Some(t.trim().to_string()));
        }
    }
    Ok(None)
}

fn strategy(path: &str, text: &str) -> Option<Strategy> {
    let mut lines = text.lines();
    let title = lines.next()?.strip_prefix("# ")?.trim().to_string();
    let backtests = lines.next()?.strip_prefix("Backtests:")?.split(',').map(|b| b.trim().to_string()).filter(|b| !b.is_empty()).collect();
    let about = lines.find(|l| !l.trim().is_empty()).unwrap_or("").replace("**", "");
    Some(Strategy { path: path.into(), title, backtests, about })
}

/// Reads files on a thread of its own, so that no other answer waits for the disk.
async fn off<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, Fail> {
    tokio::task::spawn_blocking(work).await.map_err(|e| Fail::Broken(e.to_string()))?.map_err(Fail::Broken)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nothing {}

pub async fn list(State(lab): State<Arc<Lab>>, Ask(Nothing {}): Ask<Nothing>) -> Answer<Vec<Entry>> {
    off(move || lab.reports.list()).await.map(Json)
}

pub async fn strategies(State(lab): State<Arc<Lab>>) -> Answer<Vec<Strategy>> {
    off(move || lab.reports.strategies()).await.map(Json)
}

/// A report as JSON, or a picture as it is.
pub async fn file(State(lab): State<Arc<Lab>>, Name(path): Name) -> Result<Response, Fail> {
    let (file, kind) = lab.reports.find(&path)?;
    match kind {
        Kind::Markdown => {
            let (bytes, changed) = off(move || Ok((std::fs::read(&file).map_err(|e| e.to_string())?, changed(&file)?))).await?;
            Ok(Json(Text { path, text: String::from_utf8_lossy(&bytes).into_owned(), changed }).into_response())
        }
        Kind::Picture(mime) => {
            let bytes = off(move || std::fs::read(&file).map_err(|e| e.to_string())).await?;
            Ok(([(header::CONTENT_TYPE, HeaderValue::from_static(mime))], bytes).into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reports_and_pictures_inside_the_folder_are_given() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("tl-dash-reports-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("results/a"))?;
        for f in ["results/a/report.md", "results/a/x.toml", "results/.hidden.md", "outside.md"] {
            std::fs::write(dir.join(f), "# Title\n")?;
        }
        std::os::unix::fs::symlink(dir.join("outside.md"), dir.join("results/link.md"))?;
        let r = Reports::open(Some(&dir.join("results")))?;
        assert!(r.find("a/report.md").is_ok());
        for bad in ["../outside.md", "a/../../outside.md", "/etc/passwd", "a/x.toml", ".hidden.md", "link.md", "a", ""] {
            assert!(matches!(r.find(bad), Err(Fail::Missing(_))), "{bad}");
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn a_strategy_page_names_its_backtests() {
        let s = strategy("strategies/x.md", "# Buy low\nBacktests: a, b\n\n**Sells high.** Later.\n\n## More\n");
        let want = Strategy { path: "strategies/x.md".into(), title: "Buy low".into(), backtests: vec!["a".into(), "b".into()], about: "Sells high. Later.".into() };
        assert_eq!(s, Some(want));
        assert_eq!(strategy("x", "# No backtests\n\nText"), None);
    }
}

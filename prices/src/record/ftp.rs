//! One file from a public FTP server, whole.
use crate::Res;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(60);
const LARGEST: u64 = 100 << 20;

fn connect(host: &str, port: u16) -> Res<TcpStream> {
    let e = |x: std::io::Error| format!("{host}:{port}: {x}");
    let at = (host, port).to_socket_addrs().map_err(e)?.next().ok_or_else(|| format!("{host}: no address"))?;
    let s = TcpStream::connect_timeout(&at, PATIENCE).map_err(e)?;
    s.set_read_timeout(Some(PATIENCE)).and_then(|()| s.set_write_timeout(Some(PATIENCE))).map_err(e)?;
    Ok(s)
}

struct Talk(BufReader<TcpStream>);

impl Talk {
    /// The server's answer, of one line or several; its code has to be one of `good`.
    fn answer(&mut self, good: &[&str]) -> Res<String> {
        let mut code = String::new();
        loop {
            let mut line = String::new();
            if self.0.read_line(&mut line).map_err(|x| x.to_string())? == 0 {
                return Err("the server hung up".into());
            }
            if code.is_empty() {
                code = line.get(..3).unwrap_or_default().to_string();
            }
            if line.starts_with(&format!("{code} ")) {
                return if good.contains(&code.as_str()) { Ok(line) } else { Err(format!("the server says {}", line.trim())) };
            }
        }
    }
    fn say(&mut self, what: &str, good: &[&str]) -> Res<String> {
        self.0.get_mut().write_all(format!("{what}\r\n").as_bytes()).map_err(|x| x.to_string())?;
        self.answer(good)
    }
}

/// The port in `229 Entering Extended Passive Mode (|||50123|)`.
fn port(line: &str) -> Res<u16> {
    line.split("(|||").nth(1).and_then(|x| x.split('|').next()?.parse().ok()).ok_or_else(|| format!("no port in {line:?}"))
}

pub fn fetch(host: &str, control: u16, user: &str, file: &str) -> Res<Vec<u8>> {
    let mut t = Talk(BufReader::new(connect(host, control)?));
    t.answer(&["220"])?;
    if t.say(&format!("USER {user}"), &["331", "230"])?.starts_with("331") {
        t.say("PASS ", &["230"])?;
    }
    t.say("TYPE I", &["200"])?;
    let data = connect(host, port(&t.say("EPSV", &["229"])?)?)?;
    t.say(&format!("RETR {file}"), &["125", "150"])?;
    let mut out = Vec::new();
    data.take(LARGEST).read_to_end(&mut out).map_err(|x| x.to_string())?;
    // without this word the file may be cut off
    t.answer(&["226", "250"])?;
    Ok(out)
}

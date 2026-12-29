//! What kind of paper a listing is.
//!
//! `of_listings` decides from name, exchange and shape of the ticker which listings go into the history at all. `paper` weighs, for those,
//! a suffix of the ticker, the name in the asset list, the SEC's description in the fails files (cut off after 30 characters) and
//! the CUSIP, the surest first.
use crate::securities::Listing;
use crate::{Res, Sid};
use fancy_regex::Regex;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Common,
    Adr,
    /// no name in the asset list, which lacks the old listings
    Unnamed,
    Fund,
    Spac,
    Preferred,
    Warrant,
    Unit,
    Right,
    WhenIssued,
    OtherSymbol,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Common => "common",
            Kind::Adr => "adr",
            Kind::Unnamed => "unnamed",
            Kind::Fund => "fund",
            Kind::Spac => "spac",
            Kind::Preferred => "preferred",
            Kind::Warrant => "warrant",
            Kind::Unit => "unit",
            Kind::Right => "right",
            Kind::WhenIssued => "when_issued",
            Kind::OtherSymbol => "other_symbol",
        }
    }
    pub fn kept(self) -> bool {
        matches!(self, Kind::Common | Kind::Adr | Kind::Unnamed)
    }
}

/// Exchange-traded products that ended before the first asset list, found by hand among the liquid listings without a name.
const UNNAMED_ETPS: &str = "TVIX XIV ZIV VIIX UGAZ DGAZ UWT DWT USLV DSLV UGLD DGLD OILU OILD NRGU NRGD FNGA FNGB FNGN FNGU FNGD CSJ CIU SPLG RSX \
AMJ MLPI MLPL IBTA IBTB IBTD IBTE IBTF IBTG BSCK BSCL BSCM BSCN BSCO BSJK BSJL BSJM PHB RYT TLO GASL GASX DRIP JNUG JDST LABU LABD ERX ERY TQQQ \
SQQQ BIB BIS YINN YANG EDC EDZ DUST NUGT BITI MSTX BTC IBIT VXX VXZ SVXY UVXY TZA TNA FAS FAZ SPXL SPXS SPXU UPRO SDOW UDOW BRZU RUSL RUSS";

struct Names {
    fund: Regex,
    spac: Regex,
    pref: Regex,
    adr: Regex,
    unit: Regex,
    warrant: Regex,
    right: Regex,
    own_unit: Regex,
    bundle: Regex,
    partnership: Regex,
}

fn regex(s: &str) -> Res<Regex> {
    Regex::new(s).map_err(|x| format!("{s}: {x}"))
}

/// Does the pattern occur? A search that gives up (it cannot on these short names) counts as an error in the pattern: no.
fn has(r: &Regex, s: &str) -> bool {
    r.is_match(s).unwrap_or(false)
}

impl Names {
    fn new() -> Res<Names> {
        Ok(Names {
            fund: regex(concat!(r"(?i)\b(?:ETF|ETN|ETNs|ETFs|ETP|Fund|Funds|Exchange[- ]Traded|ProShares|iShares|SPDR|Direxion|VelocityShares|",
                r"iPath|MicroSectors|Grayscale|CurrencyShares|Ultra(?:Short|Pro)?|Leveraged|Inverse|2X|3X|Municipal|",
                r"Physical (?:Gold|Silver|Platinum|Copper|Uranium))\b"))?,
            spac: regex(r"(?i)\b(?:Acquisition|Acquisitions|Blank Check|Merger Corp)\b")?,
            pref: regex(concat!(r"(?i)(?:Preferred|\bPfd\b|(?<!American )Depositary Shares? (?:Each|Representing)|\d+(?:\.\d+)?\s?%|",
                r"\bNotes?\b|Debentures?|Cumulative|Perpetual|Subordinated|Senior)"))?,
            adr: regex(r"(?i)\b(?:ADR|ADS|ADRhedged|American Depositary)\b")?,
            unit: regex(r"(?i)\bunits?\b")?,
            warrant: regex(r"(?i)\bwarrants?\b")?,
            right: regex(r"(?i)\brights?\b")?,
            own_unit: regex(r"(?i)\bL\.? ?P\b|\bLimited Partner|\bPartners\b|\bLLC (?:Common|Class [A-Z]) Units?\b|\b(?:Royalty|Petroleum) Trust\b")?,
            bundle: regex(r"(?i)\b(?:Corporate|Equity) Units?\b|\bUnits?,? (?:each|consist)|\bsub-?units?\b")?,
            partnership: regex(r"(?i)\bL\.? ?P\b")?,
        })
    }

    /// Kind from name, exchange and ticker alone. A later rule wins.
    fn kind(&self, l: &Listing, name: &str) -> Kind {
        let s = &*l.symbol;
        let exchange = l.exchange.as_deref().unwrap_or("");
        let fifth = if s.len() == 5 && s.bytes().all(|b| b.is_ascii_uppercase()) { s.as_bytes()[4] } else { 0 };
        let dot = |x: &str| s.contains(&format!(".{x}"));
        let ends = |x: &str| s.ends_with(&format!(".{x}"));
        let class = match s.split_once('.') {
            None => s,
            Some((a, "A" | "B" | "C" | "D" | "E")) => a,
            Some(_) => "",
        };
        let plain = (1..=5).contains(&class.len()) && class.bytes().all(|b| b.is_ascii_uppercase());
        if !plain && !(dot("WS") || dot("U") || dot("RT") || dot("WI") || dot("PR") || dot("P") || dot("CL")) {
            Kind::OtherSymbol
        } else if dot("WI") || dot("CL") || fifth == b'V' {
            Kind::WhenIssued
        } else if fifth == b'P' || fifth == b'X' || dot("PR") || ends("P") {
            Kind::Preferred
        } else if has(&self.right, name) || dot("RT") || fifth == b'R' {
            Kind::Right
        } else if has(&self.warrant, name) || dot("WS") || fifth == b'W' {
            Kind::Warrant
        } else if has(&self.unit, name) || ends("U") || ends("UN") || fifth == b'U' {
            Kind::Unit
        } else if (name.is_empty() && UNNAMED_ETPS.split(' ').any(|x| x == crate::base(&l.sid)))
            || has(&self.fund, name) || exchange == "ARCA" || (exchange == "BATS" && s != "CBOE") {
            Kind::Fund
        } else if has(&self.pref, name) && !has(&self.adr, name) {
            Kind::Preferred
        } else if has(&self.spac, name) {
            Kind::Spac
        } else if has(&self.adr, name) {
            Kind::Adr
        } else if name.is_empty() {
            Kind::Unnamed
        } else {
            Kind::Common
        }
    }
}

/// Of the listings without a name: those of an issuer of two or more funds are funds, of a blank-cheque company blank-cheque papers.
fn by_issuer(all: &[Listing], kinds: &mut [Kind]) {
    let issuers = |l: &Listing| l.cusips.iter().filter_map(|c| c.get(..6).map(String::from)).collect::<HashSet<_>>();
    let mut n: HashMap<(Kind, String), usize> = HashMap::new();
    for (l, k) in all.iter().zip(kinds.iter()).filter(|(_, k)| matches!(k, Kind::Fund | Kind::Spac)) {
        issuers(l).into_iter().for_each(|i| *n.entry((*k, i)).or_default() += 1);
    }
    let count = |k: Kind, i: &str| n.get(&(k, i.to_string())).copied().unwrap_or(0);
    for (l, k) in all.iter().zip(kinds.iter_mut()).filter(|(_, k)| **k == Kind::Unnamed) {
        let i = issuers(l);
        if i.iter().any(|i| count(Kind::Fund, i) >= 2) {
            *k = Kind::Fund;
        } else if i.iter().any(|i| count(Kind::Spac, i) >= 1) {
            *k = Kind::Spac;
        }
    }
}

/// The kind of each listing. Units of partnerships and royalty trusts, and the shares of blank-cheque companies, count as shares; units that
/// bundle papers do not.
pub fn of_listings(all: &[Listing]) -> Res<Vec<Kind>> {
    let r = Names::new()?;
    let name = |l: &Listing| l.name.clone().unwrap_or_default();
    let mut kinds: Vec<Kind> = all.iter().map(|l| r.kind(l, &name(l))).collect();
    by_issuer(all, &mut kinds);
    let without = |l: &Listing| r.unit.replace_all(&name(l), " ").into_owned();
    let mut plain: Vec<Kind> = all.iter().map(|l| r.kind(l, &without(l))).collect();
    by_issuer(all, &mut plain);
    for ((l, k), p) in all.iter().zip(&mut kinds).zip(&plain) {
        let (n, s) = (name(l), l.symbol.as_bytes());
        let bundle = l.symbol.ends_with(".U") || l.symbol.ends_with(".UN") || (s.len() == 5 && s[4] == b'U' && s.iter().all(u8::is_ascii_uppercase)) || has(&r.bundle, &n);
        let unit = *k == Kind::Unit && has(&r.own_unit, &n) && p.kept();
        let arca = *k == Kind::Fund && l.exchange.as_deref() == Some("ARCA") && has(&r.partnership, &n) && !has(&r.fund, &n);
        if !bundle && (unit || arca || *k == Kind::Spac) {
            *k = Kind::Common;
        }
    }
    Ok(kinds)
}

/// The paper itself, as the column `type` of the history has it.
pub const TYPES: [&str; 8] = ["share", "warrant", "right", "unit", "fund", "preferred", "note", "other"];

pub struct Papers {
    rules: Vec<(&'static str, Regex)>,
    share: Regex,
    plain: Regex,
    not_plain: Regex,
    bundle: Regex,
}

/// What is known of a listing's paper.
pub struct Known<'a> {
    pub sid: &'a Sid,
    pub symbol: &'a str,
    pub name: &'a str,
    pub kind: Kind,
    /// the type most rows of the fails files state ("plain": rows, but none says), and the CUSIP with most rows
    pub described: Option<&'a str>,
    pub cusip: Option<&'a str>,
}

impl Papers {
    pub fn new() -> Res<Papers> {
        Ok(Papers {
            rules: vec![
                ("fund", regex(concat!(r"\b(ETFS?|ETNS?|EXCHANGE[- ]TRADED|EXCH[A-Z]* TR[A-Z]*|ISHARES|PROSHARES|PROSHS|DIREXION|SPDR|MICROSECTORS|",
                    r"VANGUARD (?:INDEX|WORLD|SPEC)|CLOSED[- ]END|FUNDS?|FDS?|PORTFOLIOS? TR|SERIES PORTFOLIO|(?:PREFERRED|PFD) (?:&|AND) INCOME)\b"))?),
                ("warrant", regex(r"\b(WARRANTS?|WTS?|WRNTS?)\b")?),
                ("right", regex(r"\b(RIGHTS?|RTS|RT (?:SER|EXP)|CONTINGE\w*(?! CAP)|CVRS?(?! ENERGY| PARTNERS| REF))\b")?),
                ("preferred", regex(r"\b(PFD|PREF|PREFERRED|PRF|PERP(?:ETUAL)?|CUMULATIVE|CUM RED)\b|\bDEP(?:OSITARY)? SH(?:ARE)?S?\b")?),
                ("note", regex(r"\b(NOTES?|NTS?|DEBENTURES?|DEB|BDS|BONDS?)\b|\d\.\d+\s?%|\d%")?),
                ("unit", regex(r"\b(UNITS?|SUBUNITS?)\b")?),
            ],
            share: regex(concat!(r"\b(COMMON|COM|ORDINARY|ORD|CL(?:ASS)? [A-Z]|SHS|SH BEN INT|ADR|ADS|AMERICAN DEPOSITARY|SPONSORED|",
                r"PARTNERS\w*|LTD PART\w*|LP|L\.P\.|L P|CAP STK|TRUST|TR)\b"))?,
            plain: regex(r"COMMON STOCK|COMMON SHARES?|ORDINARY SHARES?|GLOBAL DEP|\bORD\b|AMERICAN DEP|\bADRS?\b|\bADS\b|SPONSORED|\bCOM$|\bCOM NEW$")?,
            not_plain: regex(r"WARRANT|\bWTS?\b|RIGHTS?\b|\bRTS?\b|UNITS?\b|PREFERRED|\bPFD\b|%|\bETFS?\b|\bFUND\b|\bNOTES?\b|CONTINGE")?,
            bundle: regex(r"\bUNITS?,? (?:EACH|CONSIST|1 COM|EXP)")?,
        })
    }

    /// The type that a name or description states.
    pub fn of_name(&self, name: &str) -> Option<&'static str> {
        let n = name.to_uppercase();
        if n.trim().is_empty() {
            return None;
        }
        if has(&self.bundle, &n) {
            return Some("unit");
        }
        if has(&self.plain, &n) && !has(&self.not_plain, &n) {
            return Some("share");
        }
        let share = has(&self.share, &n);
        let rule = self.rules.iter().find(|(k, r)| has(r, &n) && !(share && *k == "unit"));
        rule.map(|(k, _)| *k).or(share.then_some("share"))
    }

    /// (type, where it is from). `listed`: every ticker there is or was.
    pub fn paper(&self, x: &Known, listed: &HashSet<&str>) -> (&'static str, &'static str) {
        let s = x.symbol;
        let second = s.len() == 5 && s.bytes().all(|b| b.is_ascii_uppercase()) && listed.contains(&s[..4]);
        let last = s.as_bytes().last().copied().unwrap_or(0);
        let by_ticker = suffix(s).or(match (second, last) {
            (true, b'W') => Some("warrant"),
            (true, b'R') => Some("right"),
            (true, b'U') => Some("unit"),
            (true, b'P') => Some("preferred"),
            (true, b'V') => Some("other"),
            _ => None,
        });
        let of_kind = match x.kind {
            Kind::Fund => Some("fund"),
            Kind::Warrant => Some("warrant"),
            Kind::Right => Some("right"),
            Kind::Unit => Some("unit"),
            Kind::Preferred => Some("preferred"),
            Kind::Common | Kind::Adr | Kind::Unnamed | Kind::Spac | Kind::WhenIssued | Kind::OtherSymbol => None,
        };
        let by_cusip = x.cusip.and_then(of_cusip);
        let described = x.described.and_then(|d| TYPES.into_iter().find(|t| *t == d));
        let found = if let Some(k) = by_ticker {
            (k, "ticker")
        } else if let Some(k) = self.of_name(x.name) {
            (k, "name")
        } else if let Some(k) = described.filter(|d| *d != "share") {
            (k, "sec_description")
        } else if second && b"LZMNOGHIT".contains(&last) && described != Some("share") {
            let k = match by_cusip {
                Some("warrant") => "warrant",
                Some("note") => "note",
                Some("share") => "preferred",
                _ => "other",
            };
            (k, if by_cusip.is_some() { "ticker+cusip" } else { "ticker" })
        } else if let Some(k) = of_kind {
            (k, "kind")
        } else if described == Some("share") {
            ("share", "sec_description")
        } else if !x.name.is_empty() || x.described.is_some() {
            ("share", "no paper but a share named")
        } else {
            ("share", "nothing known")
        };
        if found.0 == "share" && x.kind == Kind::Fund { ("fund", "kind") } else { found }
    }
}

fn suffix(s: &str) -> Option<&'static str> {
    let dot = |x: &str| s.contains(&format!(".{x}"));
    if dot("WS") {
        Some("warrant")
    } else if s.ends_with(".U") || s.ends_with(".UN") {
        Some("unit")
    } else if dot("RT") {
        Some("right")
    } else if dot("PR") || s.ends_with(".P") {
        Some("preferred")
    } else if dot("WI") || dot("CL") || dot("WD") {
        Some("other")
    } else {
        None
    }
}

/// From the issue number (characters 7 and 8): letters are debt, x0 is equity, 11 to 19 a warrant or a right.
fn of_cusip(q: &str) -> Option<&'static str> {
    let b = q.as_bytes();
    match b.get(6..8) {
        Some(n) if b.len() == 9 => match (n[0], n[1]) {
            (b'0'..=b'9', b'0') => Some("share"),
            (b'1', b'1'..=b'9') => Some("warrant"),
            (b'0'..=b'9', b'0'..=b'9') => None,
            _ => Some("note"),
        },
        _ => None,
    }
}

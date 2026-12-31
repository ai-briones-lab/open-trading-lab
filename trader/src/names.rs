//! What must not be mixed: tickers, books, order ids, and shares held on either side.
use serde::{Deserialize, Serialize};
use std::fmt;
use tl_engine::types::Side;
use tl_engine::units::{Price, Shares, Usd};

macro_rules! name {
    ($(#[$doc:meta])* $t:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $t(pub String);
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<&str> for $t {
            fn from(s: &str) -> $t {
                $t(s.into())
            }
        }
    };
}
name!(
    /// As the broker writes the stock today.
    Ticker
);
name!(
    /// A strategy with money of its own inside the account.
    BookId
);
name!(
    /// Ours, `<book>-<yyyymmdd>-<n>`: the broker keeps it with the order, so that an order without an answer can be asked for.
    OrderId
);

/// Shares held, below nothing: sold short.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Held(pub i64);

impl Held {
    pub const NONE: Held = Held(0);
    pub fn of(side: Side, shares: Shares) -> Held {
        match side {
            Side::Buy => Held(shares.count() as i64),
            Side::Sell => Held(-(shares.count() as i64)),
        }
    }
    pub fn plus(self, o: Held) -> Held {
        Held(self.0 + o.0)
    }
    pub fn less(self, o: Held) -> Held {
        Held(self.0 - o.0)
    }
    /// 1 long, -1 short, 0 nothing.
    pub fn side(self) -> i64 {
        self.0.signum()
    }
    /// The order that brings this many shares; `None` for none.
    pub fn order(self) -> Option<(Side, Shares)> {
        let side = if self.0 > 0 { Side::Buy } else { Side::Sell };
        (self.0 != 0).then_some((side, Shares::new(self.0.unsigned_abs())))
    }
    pub fn shares(self) -> Shares {
        Shares::new(self.0.unsigned_abs())
    }
    /// Below nothing for a short.
    pub fn worth(self, p: Price) -> Usd {
        let usd = self.shares().at(p);
        if self.0 < 0 { -usd } else { usd }
    }
}

/// Dollars, prices, shares and sides in the record, as numbers and words that people read.
pub mod plain {
    use super::*;
    use serde::{de::Error, Deserializer, Serializer};

    pub mod price {
        use super::*;
        pub fn serialize<S: Serializer>(p: &Price, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_f64(p.dollars())
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Price, D::Error> {
            Price::new(f64::deserialize(d)?).ok_or_else(|| D::Error::custom("not a price"))
        }
    }
    pub mod maybe_price {
        use super::*;
        pub fn serialize<S: Serializer>(p: &Option<Price>, s: S) -> Result<S::Ok, S::Error> {
            p.map(Price::dollars).serialize(s)
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Option<Price>, D::Error> {
            Option::<f64>::deserialize(d)?.map(|p| Price::new(p).ok_or_else(|| D::Error::custom("not a price"))).transpose()
        }
    }
    pub mod usd {
        use super::*;
        pub fn serialize<S: Serializer>(u: &Usd, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_f64(u.dollars())
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Usd, D::Error> {
            let u = f64::deserialize(d)?;
            if u.abs() < 1e12 { Ok(Usd::new(u)) } else { Err(D::Error::custom("not an amount of money")) }
        }
    }
    pub mod shares {
        use super::*;
        pub fn serialize<S: Serializer>(n: &Shares, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_u64(n.count())
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Shares, D::Error> {
            u64::deserialize(d).map(Shares::new)
        }
    }
    pub mod side {
        use super::*;
        pub fn serialize<S: Serializer>(x: &Side, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(word(*x))
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Side, D::Error> {
            match String::deserialize(d)?.as_str() {
                "buy" => Ok(Side::Buy),
                "sell" => Ok(Side::Sell),
                x => Err(D::Error::custom(format!("not a side: {x}"))),
            }
        }
    }
    pub mod time {
        use super::*;
        use tl_engine::types::Ts;
        pub fn serialize<S: Serializer>(t: &Ts, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&crate::times::text(*t))
        }
        pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Ts, D::Error> {
            crate::times::moment(&String::deserialize(d)?).map_err(D::Error::custom)
        }
    }

    pub fn word(x: Side) -> &'static str {
        match x {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
}

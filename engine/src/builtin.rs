//! Small strategies that come with the engine: one that exercises the simulator on real data, one that writes
//! down what a strategy sees per second (for comparison with the per-second arrays of the tick studies).
use crate::strategy::{Ctx, Strategy};
use crate::types::*;
use std::sync::{Arc, Mutex};

/// From each name's `t_active`, every `every`: a market buy and a resting buy limit at the bid, then `sell_after`
/// later a market sell. Not a trading idea: it only sends orders of each kind at a fixed rhythm.
pub struct Pulse {
    pub every: Ts,
    pub sell_after: Ts,
    pub qty: u32,
    pub limit_ttl: Ts,
    bid: Vec<f64>,
}

impl Pulse {
    pub fn new(every: Ts, sell_after: Ts, qty: u32, limit_ttl: Ts) -> Pulse {
        Pulse { every, sell_after, qty, limit_ttl, bid: Vec::new() }
    }
}

impl Strategy for Pulse {
    fn on_start(&mut self, ctx: &mut Ctx) {
        self.bid = vec![0.0; ctx.names().len()];
        for (i, n) in ctx.names().iter().enumerate() {
            ctx.timer(n.t_active, (i as u64) << 1);
        }
    }
    fn on_quote(&mut self, q: &Quote, _ctx: &mut Ctx) {
        self.bid[q.sym as usize] = q.bid;
    }
    fn on_timer(&mut self, at: Ts, tag: u64, ctx: &mut Ctx) {
        let sym = (tag >> 1) as SymId;
        if tag & 1 == 1 {
            ctx.order(NewOrder { sym, side: Side::Sell, qty: self.qty, kind: OrderKind::Market });
            return;
        }
        ctx.order(NewOrder { sym, side: Side::Buy, qty: self.qty, kind: OrderKind::Market });
        let bid = self.bid[sym as usize];
        if bid > 0.0 {
            ctx.order(NewOrder { sym, side: Side::Buy, qty: self.qty, kind: OrderKind::Limit { price: bid, ttl: self.limit_ttl } });
        }
        ctx.timer(at + self.sell_after, tag | 1);
        ctx.timer(at + self.every, tag);
    }
}

/// Per second from `day_start`, the state a strategy sees at the end of the second.
#[derive(Clone, Debug, Default)]
pub struct Seconds {
    /// Last valid quote, carried forward (0 before the first).
    pub bid: Vec<f64>,
    pub ask: Vec<f64>,
    /// Shares.
    pub bid_size: Vec<u32>,
    pub ask_size: Vec<u32>,
    /// The last quote seen was invalid.
    pub bad: Vec<u8>,
    /// Shares and number of regular prints in the second.
    pub vol: Vec<u64>,
    pub n: Vec<u32>,
}

/// Writes down per second what one name looks like to a strategy without feed delay.
pub struct Recorder {
    pub sym: SymId,
    pub day_start: Ts,
    pub out: Arc<Mutex<Seconds>>,
    cur: (f64, f64, u32, u32, u8),
    /// Seconds before this one are written.
    done_to: usize,
}

impl Recorder {
    pub fn new(sym: SymId, day_start: Ts, seconds: usize) -> (Recorder, Arc<Mutex<Seconds>>) {
        let s = Seconds {
            bid: vec![0.0; seconds],
            ask: vec![0.0; seconds],
            bid_size: vec![0; seconds],
            ask_size: vec![0; seconds],
            bad: vec![0; seconds],
            vol: vec![0; seconds],
            n: vec![0; seconds],
        };
        let out = Arc::new(Mutex::new(s));
        (Recorder { sym, day_start, out: out.clone(), cur: (0.0, 0.0, 0, 0, 0), done_to: 0 }, out)
    }

    /// Writes the state in force through the second before `now`'s.
    fn catch_up(&mut self, now: Ts) {
        let mut o = self.out.lock().unwrap();
        let to = (((now - self.day_start) / SEC).max(0) as usize).min(o.bid.len());
        for s in self.done_to..to {
            (o.bid[s], o.ask[s], o.bid_size[s], o.ask_size[s], o.bad[s]) = self.cur;
        }
        self.done_to = self.done_to.max(to);
    }
}

impl Strategy for Recorder {
    /// A timer in the last nanosecond of the day carries the last state to the end.
    fn on_start(&mut self, ctx: &mut Ctx) {
        let len = self.out.lock().unwrap().bid.len() as i64;
        ctx.timer(self.day_start + len * SEC - 1, 0);
    }
    fn on_timer(&mut self, at: Ts, _tag: u64, _ctx: &mut Ctx) {
        self.catch_up(at + 1);
    }
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {
        if q.sym == self.sym {
            self.catch_up(ctx.now());
            self.cur = (q.bid, q.ask, q.bid_size, q.ask_size, 0);
        }
    }
    fn on_bad_quote(&mut self, sym: SymId, ctx: &mut Ctx) {
        if sym == self.sym {
            self.catch_up(ctx.now());
            self.cur.4 = 1;
        }
    }
    fn on_trade(&mut self, t: &Trade, ctx: &mut Ctx) {
        if t.sym == self.sym {
            self.catch_up(ctx.now());
            let s = ((ctx.now() - self.day_start) / SEC) as usize;
            let mut o = self.out.lock().unwrap();
            if s < o.vol.len() {
                o.vol[s] += t.size as u64;
                o.n[s] += 1;
            }
        }
    }
}

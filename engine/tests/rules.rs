//! Hand-made days with known answers. They fix the meaning of event order, excluded prints, delays and fills;
//! the module text of `engine.rs` is the same in words.
use std::sync::{Arc, Mutex};
use tl_engine::engine::*;
use tl_engine::feed::*;
use tl_engine::strategy::*;
use tl_engine::types::*;

const END: Ts = 100 * SEC;
const A: SymId = 0;
const B: SymId = 1;

fn q(ms: i64, sym: SymId, bid: f64, bs: u32, ask: f64, az: u32) -> Event {
    Event::Quote(Quote { ts: ms * MS, sym, bid, ask, bid_size: bs, ask_size: az })
}
fn tr(ms: i64, sym: SymId, price: f64, size: u32) -> Trade {
    Trade { ts: ms * MS, sym, price, size, off_exchange: false, class: TradeClass::Regular }
}
fn t(ms: i64, price: f64, size: u32) -> Event {
    Event::Trade(tr(ms, A, price, size))
}
fn off(ms: i64, price: f64, size: u32) -> Event {
    Event::Trade(Trade { off_exchange: true, ..tr(ms, A, price, size) })
}
fn class(ms: i64, price: f64, size: u32, class: TradeClass) -> Event {
    Event::Trade(Trade { class, ..tr(ms, A, price, size) })
}
fn halt(ms: i64) -> Event {
    Event::Halt { ts: ms * MS, sym: A }
}
fn resume(ms: i64) -> Event {
    Event::Resume { ts: ms * MS, sym: A }
}

fn market(side: Side, qty: u32) -> NewOrder {
    NewOrder { sym: A, side, qty, kind: OrderKind::Market }
}
fn limit(side: Side, qty: u32, price: f64, ttl_ms: i64) -> NewOrder {
    NewOrder { sym: A, side, qty, kind: OrderKind::Limit { price, ttl: ttl_ms * MS } }
}

#[derive(Clone, Copy)]
enum Do {
    Send(NewOrder),
    Cancel(OrderId),
}

/// Does what it is told at given times of its own clock and writes down all it sees.
struct Script {
    plan: Vec<(i64, Do)>,
    /// Order sent at the first quote seen.
    at_first_quote: Option<NewOrder>,
    log: Arc<Mutex<Vec<String>>>,
}
impl Script {
    fn say(&self, ctx: &Ctx, s: String) {
        self.log.lock().unwrap().push(format!("{} {s}", ctx.now() / MS));
    }
}
impl Strategy for Script {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for (i, (ms, _)) in self.plan.iter().enumerate() {
            ctx.timer(ms * MS, i as u64);
        }
    }
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {
        self.say(ctx, format!("quote {} {}/{}", q.sym, q.bid, q.ask));
        if let Some(o) = self.at_first_quote.take() {
            ctx.order(o);
        }
    }
    fn on_bad_quote(&mut self, sym: SymId, ctx: &mut Ctx) {
        self.say(ctx, format!("bad {sym}"));
    }
    fn on_trade(&mut self, t: &Trade, ctx: &mut Ctx) {
        self.say(ctx, format!("trade {} {}x{}", t.sym, t.price, t.size));
    }
    fn on_timer(&mut self, _at: Ts, tag: u64, ctx: &mut Ctx) {
        self.say(ctx, format!("timer {tag}"));
        match self.plan[tag as usize].1 {
            Do::Send(o) => {
                ctx.order(o);
            }
            Do::Cancel(id) => ctx.cancel(id),
        }
    }
    fn on_halt(&mut self, sym: SymId, halted: bool, ctx: &mut Ctx) {
        self.say(ctx, format!("halt {sym} {halted}"));
    }
    fn on_fill(&mut self, f: &Fill, ctx: &mut Ctx) {
        self.say(ctx, format!("fill {} {}@{}", f.order, f.qty, f.price));
    }
    fn on_done(&mut self, order: OrderId, filled: u32, why: Done, ctx: &mut Ctx) {
        self.say(ctx, format!("done {order} {filled} {why:?}"));
    }
}

const NOW: Delays = Delays { feed: 0, decide: 0, order: 0, report: 0 };
const CANCEL_REST: MarketRule = MarketRule::RestUnfilled;
const FOLLOW: MarketRule = MarketRule::RestFollows { limit: 10 * SEC };

struct Run {
    events: Vec<Event>,
    plan: Vec<(i64, Do)>,
    at_first_quote: Option<NewOrder>,
    delays: Delays,
    rules: FillRules,
    t_active: Ts,
    end: Ts,
}
impl Run {
    fn new(events: Vec<Event>, plan: Vec<(i64, NewOrder)>) -> Run {
        Run {
            events,
            plan: plan.into_iter().map(|(t, o)| (t, Do::Send(o))).collect(),
            at_first_quote: None,
            delays: NOW,
            rules: FillRules { market: CANCEL_REST, limit: LimitRule::Middle, stale_after: None },
            t_active: 0,
            end: END,
        }
    }
    fn market(mut self, m: MarketRule) -> Run {
        self.rules.market = m;
        self
    }
    fn limit(mut self, l: LimitRule) -> Run {
        self.rules.limit = l;
        self
    }
    fn stale(mut self, ms: i64) -> Run {
        self.rules.stale_after = Some(ms * MS);
        self
    }
    fn delays(mut self, feed: i64, decide: i64, order: i64, report: i64) -> Run {
        self.delays = Delays { feed: feed * MS, decide: decide * MS, order: order * MS, report: report * MS };
        self
    }
    fn go(self) -> (DayResult, Vec<String>) {
        let log = Arc::new(Mutex::new(vec![]));
        let names: Vec<Name> =
            ["AAA", "BBB"].iter().map(|s| Name { symbol: s.to_string(), t_active: self.t_active }).collect();
        let lane = Lane {
            name: "script".into(),
            delays: self.delays,
            rules: self.rules,
            strategy: Box::new(Script { plan: self.plan, at_first_quote: self.at_first_quote, log: log.clone() }),
        };
        let r = run_day(&mut VecFeed::new(self.events), &names, vec![lane], 0, self.end);
        let l = log.lock().unwrap().clone();
        (r, l)
    }
    /// Fills as (ms, qty, price), and (filled, why, ended ms) of each order.
    fn fills(self) -> (Vec<(i64, u32, f64)>, Vec<(u32, Done, i64)>) {
        let r = self.go().0;
        let l = &r.lanes[0];
        (
            l.fills.iter().map(|f| (f.ts / MS, f.qty, f.price)).collect(),
            l.orders.iter().map(|o| (o.filled, o.done, o.ended / MS)).collect(),
        )
    }
}

// ---- feed rules

#[test]
fn stream_order_is_time_then_halts_quotes_trades_then_symbol_then_file_order() {
    let ev = vec![
        Event::Trade(tr(5, B, 2.0, 1)),
        Event::Trade(tr(5, A, 1.0, 1)),
        Event::Trade(tr(5, A, 1.5, 2)),
        q(5, B, 1.0, 100, 2.0, 100),
        q(5, A, 1.0, 100, 2.0, 100),
        halt(5),
        Event::Trade(tr(4, B, 9.0, 1)),
    ];
    let want = vec![ev[6], ev[5], ev[4], ev[3], ev[1], ev[2], ev[0]];
    let mut f = VecFeed::new(ev);
    let got: Vec<Event> = std::iter::from_fn(|| f.next()).collect();
    assert_eq!(got, want);
}

#[test]
fn condition_codes() {
    for c in ["@,T,I", "@,F,T,I", " ,I"] {
        assert_eq!(classify(c), TradeClass::OddLot, "{c:?}");
    }
    assert_eq!([classify("@,6,X"), classify("@,6,I"), classify("@,6,M")], [TradeClass::Closing, TradeClass::OddLot, TradeClass::Special]);
    for c in ["@", " ,F", "@,O,X", " ,5", ""] {
        assert_eq!(classify(c), TradeClass::Regular, "{c:?}");
    }
    for c in ["@,Z", " ,F,Z", "@,U", "@,U,I", "@,P", "@,4,Z"] {
        assert_eq!(classify(c), TradeClass::Late, "{c:?}");
    }
    for c in ["@,C", "@,4,I", "@,I,4", "@,7,V", "@,M", "@,Q", "@,9", " ,B", "W,T", "@,R", "@,N"] {
        assert_eq!(classify(c), TradeClass::Special, "{c:?}");
    }
}

#[test]
fn quote_sizes_changed_from_round_lots_to_shares() {
    assert_eq!(quote_size_unit("2018-01-05"), 100);
    assert_eq!(quote_size_unit("2025-10-31"), 100);
    assert_eq!(quote_size_unit("2025-11-03"), 1);
    assert_eq!(quote_size_unit("2025-12-02"), 1);
}

// ---- what a strategy sees, and when

#[test]
fn late_and_special_prints_and_bad_quotes_are_hidden_and_counted() {
    let (r, log) = Run::new(
        vec![
            q(1000, A, 1.0, 100, 1.1, 100),
            class(1100, 5.0, 100, TradeClass::Late),
            class(1200, 6.0, 100, TradeClass::Special),
            t(1300, 1.1, 50),
            q(1400, A, 1.2, 100, 1.1, 100), // crossed
            q(1500, A, 1.1, 100, 1.1, 100), // locked
            q(1600, A, 0.0, 0, 1.1, 100),   // no bid
            q(1700, A, 1.0, 100, 1.1, 0),   // no size
            q(1800, A, 1.0, 100, 1.2, 100),
        ],
        vec![],
    )
    .go();
    assert_eq!(
        log,
        ["1000 quote 0 1/1.1", "1300 trade 0 1.1x50", "1400 bad 0", "1500 bad 0", "1600 bad 0", "1700 bad 0", "1800 quote 0 1/1.2"]
    );
    assert_eq!(r.counts, Counts { quotes: 6, invalid_quotes: 4, trades: 3, late_trades: 1, special_trades: 1, bars: 0 });
}

#[test]
fn every_delay_is_applied_once() {
    // Printed at 1000, seen at 1060, sent at 1070, at the market at 1140, known at 1190.
    let mut r = Run::new(vec![q(1000, A, 1.0, 100, 1.1, 300), q(1139, A, 1.0, 100, 1.2, 300), q(1140, A, 1.0, 100, 1.3, 300)], vec![])
        .delays(60, 10, 70, 50);
    r.at_first_quote = Some(market(Side::Buy, 100));
    let (r, log) = r.go();
    let o = &r.lanes[0].orders[0];
    assert_eq!((o.decided, o.arrived, o.ended), (1060 * MS, 1140 * MS, 1140 * MS));
    // The quote stamped at the very moment of arrival is not yet there.
    assert_eq!(r.lanes[0].fills.len(), 1);
    let f = r.lanes[0].fills[0];
    assert_eq!((f.ts, f.price, f.qty), (1140 * MS, 1.2, 100));
    assert_eq!(f.quote.map(|q| q.ts), Some(1139 * MS));
    assert_eq!(
        log,
        ["1060 quote 0 1/1.1", "1190 fill 1 100@1.2", "1190 done 1 100 Filled", "1199 quote 0 1/1.2", "1200 quote 0 1/1.3"]
    );
}

#[test]
fn timer_on_a_second_sees_exactly_the_seconds_before_it() {
    let (_, log) = Run::new(
        vec![t(1999, 1.0, 1), t(2000, 2.0, 1), q(1000, A, 1.0, 100, 1.1, 100)],
        vec![(2000, market(Side::Buy, 100))],
    )
    .go();
    assert_eq!(
        log,
        ["1000 quote 0 1/1.1", "1999 trade 0 1x1", "2000 timer 0", "2000 fill 1 100@1.1", "2000 done 1 100 Filled", "2000 trade 0 2x1"]
    );
}

#[test]
fn zero_delay_order_is_handled_before_the_next_event_of_the_same_moment() {
    let mut r = Run::new(vec![q(1000, A, 1.0, 100, 1.1, 100), q(1000, A, 1.0, 100, 1.5, 100)], vec![]);
    r.at_first_quote = Some(market(Side::Buy, 100));
    assert_eq!(r.fills().0, [(1000, 100, 1.1)]);
}

#[test]
fn halts_are_seen_with_the_feed_delay() {
    let (_, log) = Run::new(vec![halt(1000), resume(2000)], vec![]).delays(60, 0, 0, 0).go();
    assert_eq!(log, ["1060 halt 0 true", "2060 halt 0 false"]);
}

#[test]
fn orders_before_t_active_are_rejected_but_events_are_seen() {
    let mut r = Run::new(
        vec![q(1000, A, 1.0, 100, 1.1, 100)],
        vec![(1999, market(Side::Buy, 100)), (2000, market(Side::Buy, 100)), (2001, market(Side::Buy, 0))],
    );
    r.t_active = 2000 * MS;
    let (r, log) = r.go();
    assert_eq!(log[0], "1000 quote 0 1/1.1");
    let o: Vec<_> = r.lanes[0].orders.iter().map(|o| (o.done, o.arrived / MS)).collect();
    assert_eq!(o, [(Done::Rejected, 1999), (Done::Filled, 2000), (Done::Rejected, 2001)]);
}

// ---- market orders

#[test]
fn order_larger_than_the_size_shown() {
    let ev = || {
        vec![
            q(1000, A, 1.0, 100, 1.10, 300),
            q(2000, A, 1.0, 500, 1.10, 300), // only the bid side changed: nothing new at the ask
            q(3000, A, 1.0, 500, 1.10, 400), // 100 more at the same price
            q(4000, A, 1.0, 500, 1.12, 200), // another price: all of it
            q(5000, A, 1.0, 500, 1.15, 900),
        ]
    };
    let plan = || vec![(1500, market(Side::Buy, 1000))];
    let (f, o) = Run::new(ev(), plan()).fills();
    assert_eq!(f, [(1500, 300, 1.10)]);
    assert_eq!(o, [(300, Done::SizeExhausted, 1500)]);
    let (f, o) = Run::new(ev(), plan()).market(FOLLOW).fills();
    assert_eq!(f, [(1500, 300, 1.10), (3000, 100, 1.10), (4000, 200, 1.12), (5000, 400, 1.15)]);
    assert_eq!(o, [(1000, Done::Filled, 5000)]);
}

#[test]
fn following_stops_at_its_time_limit() {
    let ev = vec![q(1000, A, 1.0, 100, 1.1, 300), q(11_499, A, 1.0, 100, 1.2, 100), q(11_500, A, 1.0, 100, 1.3, 900)];
    let (f, o) = Run::new(ev, vec![(1500, market(Side::Buy, 1000))]).market(FOLLOW).fills();
    assert_eq!(f, [(1500, 300, 1.1), (11_499, 100, 1.2)]);
    assert_eq!(o, [(400, Done::Expired, 11_500)]);
}

#[test]
fn size_taken_from_a_quote_is_gone() {
    let ev = vec![
        q(1000, A, 1.0, 300, 1.1, 300),
        q(3000, A, 1.0, 300, 1.1, 50), // fewer shown than were left (90)
        q(4000, A, 1.0, 300, 1.1, 80), // 30 more
    ];
    let plan = vec![
        (2000, market(Side::Buy, 200)),
        (2100, market(Side::Buy, 10)), // 90 left after it
        (2200, market(Side::Sell, 300)), // the bid side has its own size
        (3500, market(Side::Buy, 500)), // 50
        (4500, market(Side::Buy, 500)), // 30
        (4600, market(Side::Buy, 500)), // nothing left
    ];
    let (f, o) = Run::new(ev, plan).fills();
    assert_eq!(f, [(2000, 200, 1.1), (2100, 10, 1.1), (2200, 300, 1.0), (3500, 50, 1.1), (4500, 30, 1.1)]);
    assert_eq!(o[5], (0, Done::SizeExhausted, 4600));
}

#[test]
fn sell_fills_at_the_bid() {
    let (f, _) = Run::new(vec![q(1000, A, 1.0, 200, 1.1, 50)], vec![(1500, market(Side::Sell, 150))]).fills();
    assert_eq!(f, [(1500, 150, 1.0)]);
}

#[test]
fn no_fill_from_a_crossed_quote() {
    let ev = || {
        vec![
            q(1000, A, 1.0, 100, 1.1, 100),
            q(2000, A, 1.2, 100, 1.1, 100), // crossed: the quote of 1000 is no longer in force
            q(3000, A, 1.0, 100, 1.3, 100),
        ]
    };
    let plan = || vec![(2500, market(Side::Buy, 100))];
    assert_eq!(Run::new(ev(), plan()).fills(), (vec![], vec![(0, Done::InvalidQuote, 2500)]));
    assert_eq!(Run::new(ev(), plan()).market(FOLLOW).fills(), (vec![(3000, 100, 1.3)], vec![(100, Done::Filled, 3000)]));
}

#[test]
fn an_invalid_quote_clears_the_memory_of_size_taken() {
    let ev = vec![q(1000, A, 1.0, 100, 1.1, 100), q(2000, A, 1.2, 100, 1.1, 100), q(3000, A, 1.0, 100, 1.1, 100)];
    let (f, _) = Run::new(ev, vec![(1500, market(Side::Buy, 100)), (3500, market(Side::Buy, 100))]).fills();
    assert_eq!(f, [(1500, 100, 1.1), (3500, 100, 1.1)]);
}

#[test]
fn no_quote_yet() {
    let ev = || vec![q(2000, A, 1.0, 100, 1.1, 100)];
    let plan = || vec![(1000, market(Side::Buy, 100))];
    assert_eq!(Run::new(ev(), plan()).fills().1, [(0, Done::NoQuote, 1000)]);
    assert_eq!(Run::new(ev(), plan()).market(FOLLOW).fills().0, [(2000, 100, 1.1)]);
}

#[test]
fn stale_quote() {
    let ev = || vec![q(1000, A, 1.0, 100, 1.1, 100), q(9000, A, 1.0, 100, 1.1, 100)];
    let plan = |at| vec![(at, market(Side::Buy, 100))];
    assert_eq!(Run::new(ev(), plan(6000)).stale(5000).fills().1, [(100, Done::Filled, 6000)]); // not older than 5 s
    assert_eq!(Run::new(ev(), plan(6001)).stale(5000).fills().1, [(0, Done::StaleQuote, 6001)]);
    // Same price and size shown again: the quote is fresh and nothing was taken from it.
    assert_eq!(Run::new(ev(), plan(6001)).stale(5000).market(FOLLOW).fills().0, [(9000, 100, 1.1)]);
    assert_eq!(Run::new(ev(), plan(8000)).fills().0, [(8000, 100, 1.1)]);
}

#[test]
fn halt_fills_nothing() {
    let ev = || {
        vec![
            q(1000, A, 1.0, 100, 1.1, 100),
            halt(2000),
            q(3000, A, 1.0, 100, 1.2, 100), // quoted during the halt: not tradeable
            resume(5000),
            q(6000, A, 1.4, 100, 1.5, 100),
        ]
    };
    let at = |ms| vec![(ms, market(Side::Buy, 100))];
    assert_eq!(Run::new(ev(), at(4000)).fills().1, [(0, Done::Halted, 4000)]);
    assert_eq!(Run::new(ev(), at(4000)).market(FOLLOW).fills().0, [(6000, 100, 1.5)]);
    assert_eq!(Run::new(ev(), at(5500)).market(FOLLOW).fills().0, [(5500, 100, 1.2)]);
    // Nothing quoted since the halt began: nothing in force after the resume.
    let silent = vec![q(1000, A, 1.0, 100, 1.1, 100), halt(2000), resume(5000)];
    assert_eq!(Run::new(silent, at(5500)).fills().1, [(0, Done::NoQuote, 5500)]);
}

#[test]
fn a_halt_stops_only_its_name() {
    let ev = vec![q(1000, B, 1.0, 100, 1.1, 100), halt(2000)];
    let (f, _) = Run::new(ev, vec![(3000, NewOrder { sym: B, ..market(Side::Buy, 100) })]).fills();
    assert_eq!(f, [(3000, 100, 1.1)]);
}

// ---- limit orders

#[test]
fn which_prints_fill_a_resting_buy() {
    let run = |e: Event, l: LimitRule| {
        Run::new(vec![q(1000, A, 1.00, 100, 1.10, 100), e], vec![(1500, limit(Side::Buy, 100, 1.05, 30_000))]).limit(l).fills().0
    };
    use LimitRule::*;
    let yes = vec![(2000, 100, 1.05)];
    let no: Vec<(i64, u32, f64)> = vec![];
    for (e, strict, middle, generous) in [
        (t(2000, 1.04, 100), &yes, &yes, &yes),
        (t(2000, 1.05, 100), &no, &no, &yes), // at the limit: the queue may be ahead of us
        (off(2000, 1.04, 100), &no, &no, &yes),
        (t(2000, 1.06, 100), &no, &no, &no),
        (class(2000, 1.04, 100, TradeClass::Late), &no, &no, &no),
        (class(2000, 1.04, 100, TradeClass::Special), &no, &no, &no),
    ] {
        assert_eq!(&run(e, Strict), strict, "{e:?}");
        assert_eq!(&run(e, Middle), middle, "{e:?}");
        assert_eq!(&run(e, Generous), generous, "{e:?}");
    }
    // Odd lot: 99 shares, so at most 99 fill, and not under the strict rule.
    assert_eq!(run(t(2000, 1.04, 99), Strict), no);
    assert_eq!(run(t(2000, 1.04, 99), Middle), [(2000, 99, 1.05)]);
}

#[test]
fn resting_sell_is_the_mirror() {
    let run = |p| {
        Run::new(vec![q(1000, A, 1.00, 100, 1.10, 100), t(2000, p, 100)], vec![(1500, limit(Side::Sell, 100, 1.05, 30_000))]).fills().0
    };
    assert_eq!(run(1.06), [(2000, 100, 1.05)]);
    assert!(run(1.05).is_empty());
    assert!(run(1.04).is_empty());
}

#[test]
fn a_print_fills_at_most_its_size_first_come_first_served() {
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 100), t(2000, 1.02, 150), t(3000, 1.02, 100)];
    let (f, o) =
        Run::new(ev, vec![(1500, limit(Side::Buy, 100, 1.05, 30_000)), (1600, limit(Side::Buy, 100, 1.06, 30_000))]).fills();
    assert_eq!(f, [(2000, 100, 1.05), (2000, 50, 1.06), (3000, 50, 1.06)]);
    assert_eq!(o, [(100, Done::Filled, 2000), (100, Done::Filled, 3000)]);
}

#[test]
fn print_at_the_moment_of_arrival_counts_and_at_expiry_does_not() {
    // The order is there first; its end comes before the event of the same moment.
    let run = |ms| {
        Run::new(vec![q(1000, A, 1.00, 100, 1.10, 100), t(ms, 1.04, 100)], vec![(1500, limit(Side::Buy, 100, 1.05, 1000))]).fills()
    };
    assert!(run(1499).0.is_empty());
    assert_eq!(run(1500).0, [(1500, 100, 1.05)]);
    assert_eq!(run(2499).0, [(2499, 100, 1.05)]);
    assert_eq!(run(2500), (vec![], vec![(0, Done::Expired, 2500)]));
}

#[test]
fn marketable_limit_takes_the_quote_and_rests() {
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 60), t(2000, 1.11, 500), t(3000, 1.10, 500)];
    let (f, o) = Run::new(ev, vec![(1500, limit(Side::Buy, 100, 1.12, 30_000))]).fills();
    assert_eq!(f, [(1500, 60, 1.10), (2000, 40, 1.12)]);
    assert_eq!(o, [(100, Done::Filled, 2000)]);
}

#[test]
fn far_side_reaching_a_resting_limit_is_counted_not_filled() {
    let ev = vec![
        q(1000, A, 1.00, 100, 1.10, 100),
        q(2000, A, 1.00, 100, 1.05, 100),
        q(3000, A, 1.00, 100, 1.03, 100),
    ];
    let (r, _) = Run::new(ev, vec![(1500, limit(Side::Buy, 100, 1.05, 5000))]).go();
    assert!(r.lanes[0].fills.is_empty());
    assert_eq!(r.lanes[0].quote_reached_limit, 1);
    assert_eq!(r.lanes[0].orders[0].done, Done::Expired);
}

#[test]
fn under_middle_or_quote_the_far_side_at_the_limit_fills_what_it_shows() {
    let ev = vec![
        q(1000, A, 1.00, 100, 1.10, 100),
        q(2000, A, 1.00, 100, 1.06, 100), // above the limit: nothing
        q(3000, A, 1.00, 100, 1.05, 60),
        q(4000, A, 1.00, 100, 1.05, 60), // the same 60 shares: gone
        q(5000, A, 1.04, 100, 1.03, 100), // crossed: no quote to trade on
        t(5500, 1.05, 100),              // at the limit: as under Middle
        q(6000, A, 1.00, 100, 1.03, 100),
    ];
    let (f, o) = Run::new(ev, vec![(1500, limit(Side::Buy, 100, 1.05, 30_000))]).limit(LimitRule::MiddleOrQuote).fills();
    assert_eq!(f, [(3000, 60, 1.05), (6000, 40, 1.05)]);
    assert_eq!(o, [(100, Done::Filled, 6000)]);
    // Two orders share what is shown; a sell is the mirror; prints through the limit still fill; a halt fills nothing.
    let two = vec![(1500, limit(Side::Buy, 100, 1.05, 30_000)), (1600, limit(Side::Buy, 100, 1.06, 30_000))];
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 100), q(2000, A, 1.00, 100, 1.04, 150)];
    assert_eq!(Run::new(ev, two).limit(LimitRule::MiddleOrQuote).fills().0, [(2000, 100, 1.05), (2000, 50, 1.06)]);
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 100), q(2000, A, 1.07, 70, 1.10, 100), t(3000, 1.08, 30)];
    let sell = vec![(1500, limit(Side::Sell, 100, 1.06, 30_000))];
    assert_eq!(Run::new(ev, sell).limit(LimitRule::MiddleOrQuote).fills().0, [(2000, 70, 1.06), (3000, 30, 1.06)]);
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 100), halt(1800), q(2000, A, 1.00, 100, 1.04, 100)];
    let one = vec![(1500, limit(Side::Buy, 100, 1.05, 30_000))];
    assert!(Run::new(ev, one).limit(LimitRule::MiddleOrQuote).fills().0.is_empty());
}

#[test]
fn resting_limit_survives_a_halt_without_fills() {
    let ev = vec![q(1000, A, 1.00, 100, 1.10, 100), halt(2000), t(3000, 0.90, 100), resume(4000), t(5000, 0.80, 100)];
    let (f, _) = Run::new(ev, vec![(1500, limit(Side::Buy, 100, 1.05, 30_000))]).fills();
    assert_eq!(f, [(5000, 100, 1.05)]);
}

#[test]
fn cancel_travels_like_an_order() {
    let ev = |ms| vec![q(1000, A, 1.00, 100, 1.10, 100), t(ms, 1.04, 60)];
    let run = |ms| {
        let mut r = Run::new(ev(ms), vec![(1500, limit(Side::Buy, 100, 1.05, 30_000))]).delays(0, 0, 100, 0);
        r.plan.push((2000, Do::Cancel(1)));
        r.fills()
    };
    assert_eq!(run(2099), (vec![(2099, 60, 1.05)], vec![(60, Done::Cancelled, 2100)]));
    assert_eq!(run(2100), (vec![], vec![(0, Done::Cancelled, 2100)]));
}

// ---- the run as a whole

#[test]
fn what_is_due_before_the_end_happens_after_the_last_event() {
    let mut r = Run::new(
        vec![q(1000, A, 1.0, 100, 1.1, 100)],
        vec![(5000, market(Side::Buy, 100)), (8000, limit(Side::Buy, 100, 0.9, 30_000)), (9950, market(Side::Buy, 1)), (10_000, market(Side::Buy, 1))],
    )
    .delays(60, 0, 100, 0);
    r.end = 10_000 * MS;
    let (r, _) = r.go();
    let o: Vec<_> = r.lanes[0].orders.iter().map(|o| (o.done, o.arrived / MS, o.ended / MS)).collect();
    assert_eq!(o, [(Done::Filled, 5100, 5100), (Done::EndOfRun, 8100, 10_000), (Done::EndOfRun, 10_050, 10_000)]);
}

/// Buys when the ask falls, sells when it rises, so its decisions depend on everything it has seen.
struct Reactive(f64);
impl Strategy for Reactive {
    fn on_quote(&mut self, q: &Quote, ctx: &mut Ctx) {
        if self.0 > 0.0 && (q.ask - self.0).abs() > EPS {
            let side = if q.ask < self.0 { Side::Buy } else { Side::Sell };
            ctx.order(NewOrder { sym: q.sym, side, qty: 70, kind: OrderKind::Market });
            ctx.order(NewOrder { sym: q.sym, side, qty: 50, kind: OrderKind::Limit { price: q.mid(), ttl: 3 * SEC } });
        }
        self.0 = q.ask;
    }
}

/// A made-up day from a fixed generator: 20,000 events in two names.
fn noisy_day() -> Vec<Event> {
    let mut x: u64 = 42;
    let mut r = move |n: u64| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (x >> 33) % n
    };
    (0..20_000)
        .map(|_| {
            let ms = r(95_000) as i64;
            let sym = r(2) as SymId;
            let bid = 1.0 + r(20) as f64 / 100.0;
            if r(2) == 0 {
                q(ms, sym, bid, r(5) as u32 * 100, bid + (r(6) as f64 - 1.0) / 100.0, r(5) as u32 * 100)
            } else {
                Event::Trade(Trade { off_exchange: r(3) == 0, ..tr(ms, sym, bid, 1 + r(300) as u32) })
            }
        })
        .collect()
}

fn reactive(ev: Vec<Event>, settings: &[(Delays, FillRules)]) -> DayResult {
    let names = [Name { symbol: "AAA".into(), t_active: 0 }, Name { symbol: "BBB".into(), t_active: 0 }];
    let lanes = settings
        .iter()
        .enumerate()
        .map(|(i, (d, r))| Lane { name: format!("{i}"), delays: *d, rules: *r, strategy: Box::new(Reactive(0.0)) })
        .collect();
    run_day(&mut VecFeed::new(ev), &names, lanes, 0, END)
}

fn settings() -> Vec<(Delays, FillRules)> {
    let d = |f, o| Delays { feed: f * MS, decide: MS, order: o * MS, report: f * MS };
    vec![
        (d(60, 70), FillRules { market: FOLLOW, limit: LimitRule::Strict, stale_after: Some(SEC) }),
        (d(0, 1000), FillRules { market: CANCEL_REST, limit: LimitRule::Generous, stale_after: None }),
        (NOW, FillRules { market: FOLLOW, limit: LimitRule::Middle, stale_after: None }),
    ]
}

#[test]
fn no_look_ahead_decisions_before_the_cut_are_the_same() {
    let cut = 50 * SEC;
    let full = reactive(noisy_day(), &settings());
    let part = reactive(noisy_day().into_iter().filter(|e| e.ts() < cut).collect(), &settings());
    for (f, p) in full.lanes.iter().zip(&part.lanes) {
        let sent = |l: &LaneResult| l.orders.iter().filter(|o| o.decided < cut).map(|o| (o.id, o.decided, o.order)).collect::<Vec<_>>();
        let filled = |l: &LaneResult| l.fills.iter().filter(|x| x.ts < cut).copied().collect::<Vec<_>>();
        assert!(sent(f).len() > 1000 && filled(f).len() > 100);
        assert_eq!(sent(f), sent(p));
        assert_eq!(filled(f), filled(p));
    }
}

#[test]
fn same_input_same_output_and_lanes_do_not_touch_each_other() {
    let all = reactive(noisy_day(), &settings());
    assert_eq!(all, reactive(noisy_day(), &settings()));
    for (i, s) in settings().iter().enumerate() {
        let alone = reactive(noisy_day(), &[*s]);
        assert_eq!(alone.lanes[0].orders, all.lanes[i].orders);
        assert_eq!(alone.lanes[0].fills, all.lanes[i].fills);
    }
}

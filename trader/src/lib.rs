//! Trades strategies on a broker's account: a paper account, or one with real money.
//!
//! Every minute of a session: the prices (`bars`), what each strategy wants with them (`calls`), the orders that bring its book there (`desk`), what became of
//! the orders, the limits on losses, and a comparison with what the broker says is held (`trader`). Everything that happens is written down before it is acted
//! on (`record`), and what is held follows from that file alone (`state`), so the program may be stopped and started at any moment.
//!
//! The strategies are the same objects that the engine runs on stored prices. Orders go to the market; nothing is held overnight.
pub mod alpaca;
pub mod bars;
pub mod calls;
pub mod commands;
pub mod desk;
pub mod fact;
pub mod gateway;
pub mod names;
pub mod record;
pub mod risk;
pub mod setup;
pub mod state;
pub mod status;
pub mod times;
pub mod trader;

pub type Res<T> = Result<T, String>;

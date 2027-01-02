//! `huginn-daemon`: one process that serves one mind over CultNet.
//!
//! The crate owns four things and no rule. `startup` owns "may this process
//! serve this mind", by delegating to `Mind::open` and refusing before
//! anything listens. `index` owns when the mind's documents are embedded and
//! written to the vector store, off the serving path. `Daemon::handle` owns "which `Mind` method answers this
//! request": it dispatches, it asks `Mind::require_instance` for every read
//! that names an instance, and it compares nothing itself. `serve` owns "which
//! session gets which reply" and whether an answer is delivered whole, deferred or refused; `bodies`
//! owns how long and how much of a deferred answer is held.
//!
//! Every admission rule, the instance check, the receipt, the derived status
//! and the wire vocabulary are `huginn-mind`'s. The leaf and the store type
//! are reached through `huginn_mind`, so one crate pins one revision of each.

pub mod bodies;
pub mod daemon;
pub mod desk_door;
pub mod index;
pub mod serve;
pub mod sources;

#[cfg(test)]
mod desk_door_tests;

#[cfg(test)]
mod semantic_tests;

pub use daemon::{ActivityTicket, Daemon, Found, Handled, Hits, IndexSink, Search, SearchTicket, runtime_id};
pub use desk_door::DeskDoor;
pub use serve::{Options, ServeOptions, Started, parse_options, run, startup};

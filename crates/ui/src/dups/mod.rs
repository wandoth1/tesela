//! The duplicate finder's screen (PLAN.md §3.12). The engine is `tesela-dupes` and the deletion is the cleaner's: here is
//! what the user sees and chooses.
//!
//! * [`select`]: what is ticked and what may be (pure).
//! * [`source`]: where results come from, real or simulated, and what a search never looks at.
//! * [`flow`]: setup, search, results and sending, with their threads.
//! * [`view`]: the drawing.

pub(crate) mod flow;
pub(crate) mod select;
pub(crate) mod source;
pub(crate) mod view;

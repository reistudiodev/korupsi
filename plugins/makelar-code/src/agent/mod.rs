//! The engine-neutral middle of Makelar Code: what engines report
//! (`event`), what the panel asks of them (`op`), and what each can do
//! (`caps`). Nothing here knows an engine's wire format.

pub mod caps;
pub mod event;
pub mod kind;
pub mod op;

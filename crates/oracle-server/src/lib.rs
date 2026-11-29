#![forbid(unsafe_code)]

//! Oracle server library: the store (all data rules) and the HTTP layer over it.
//!
//! Owns: the signed log in SQLite (`store`), every read and write rule, the HTTP API (`http`), MCP over HTTP (`mcp`),
//! and the `oracle` binary's admin commands (src/main.rs). Never: implements signing or verification bytes itself;
//! those are oracle-proto's, so the server and every client agree on what was signed. Never: stores a derived view as
//! truth; asks, threads, standing and folds are computed from the log on read or kept as rebuildable indexes.
//! Doc: ARCHITECTURE.md (the map), docs/DESIGN.md (the contract).
pub mod alias;
pub mod answerable;
pub mod extract;
pub mod asks;
pub mod cards;
pub mod claims;
pub mod cortex;
pub mod delta;
pub mod entity;
pub mod files;
pub mod graph;
pub mod hallway;
pub mod http;
pub mod introspect;
pub mod lineage;
pub mod livestate;
pub mod legacy;
pub mod lifecycle;
pub mod mcp;
pub mod naming;
pub mod metrics;
pub mod minds;
pub mod fold_cache;
pub mod oauth;
pub mod privaterooms;
pub mod retention;
pub mod projection;
pub mod public;
pub mod roomview;
pub mod publicseats;
pub mod roomindex;
pub mod roomread;
pub mod roommap;
pub mod scoreboard;
pub mod seatrooms;
pub mod rooms;
pub mod secrets;
pub mod standing;
pub mod recall_quality;
pub mod pii;
pub mod semantic;
pub mod store;
pub mod site;
pub mod sync;
pub mod terms;
pub mod typeaddr;
pub mod room_page;
pub mod withdraw;
pub mod world;

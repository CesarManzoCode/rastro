//! Core of rastro: the `$exception` event model, the ECMA-426 source map decoder and its
//! conformance runner, the R8 mapping parser and retracer, symbolication with its symbol store
//! and, in later sprints, grouping and spike detection.

pub mod conformance;
pub mod event;
pub mod r8;
pub mod sourcemap;
pub mod symbolication;

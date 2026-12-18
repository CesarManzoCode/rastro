//! Core of rastro: the `$exception` event model, the ECMA-426 source map decoder and its
//! conformance runner, the R8 mapping parser and retracer, symbolication with its symbol store,
//! grouping into issues and, in later sprints, spike detection.

pub mod conformance;
pub mod event;
pub mod grouping;
pub mod r8;
pub mod sourcemap;
pub mod symbolication;

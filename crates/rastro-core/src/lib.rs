//! Core of rastro: the `$exception` event model, the ECMA-426 source map decoder and its
//! conformance runner, the R8 mapping parser and retracer, symbolication with its symbol store,
//! grouping into issues, spike detection and the alert cardinality limiter.

pub mod alerts;
pub mod conformance;
pub mod event;
pub mod grouping;
pub mod r8;
pub mod sourcemap;
pub mod spikes;
pub mod symbolication;

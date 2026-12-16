//! The raster pipeline: document → pages → grey bands → dithered 1-bit
//! bands → the driver's encoder.
//!
//! `geometry` computes and validates page geometry; `produce` decodes and
//! rasterizes on a blocking thread and streams [`SourceEvent`]s over a
//! bounded channel. Raw jobs bypass rasterization.

pub(crate) mod geometry;
mod produce;

#[cfg(test)]
pub(crate) use produce::{ProducerFault, with_fault as with_producer_fault};
pub(crate) use produce::{
    ProducerPlan, SourceEvent, expected_physical_labels, native_copies, spawn as spawn_producer,
};

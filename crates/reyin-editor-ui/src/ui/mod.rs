//! Shared design-system primitives of the Ink & Paper visual system. Every screen composes these; screen content itself stays
//! in the package that owns it.
//!
//! Components use semantic colour roles only and never a primitive token.
//!
//! Some primitives are mounted by the canvas, Inspector, library and print-flow modules rather than by the shell
//! (the print stepper, the empty state, field groups); each one has a mount test
//! here, so an item that the current shell does not call yet is expected.
#![allow(dead_code)]

pub(crate) mod card;
pub(crate) mod dialog;
pub(crate) mod empty;
pub(crate) mod field;
pub(crate) mod fold;
pub(crate) mod icons;
pub(crate) mod menu;
pub(crate) mod stepper;
pub(crate) mod tabs;
pub(crate) mod toast;
pub(crate) mod tokens;
pub(crate) mod toolbar;

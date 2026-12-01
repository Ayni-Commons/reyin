//! The view-model of the batch job: the five steps, the job state they share, and the
//! first two steps in full.
//!
//! * [`job`]: [`job::Step`], [`job::BatchJob`] (what the job holds between steps: host handles,
//!   the template choice, the confirmations; no cell value and no path) and `can_enter`.
//! * [`data_step`]: step 1, pick a data file. Everything the screen shows about the file, the
//!   states of mockup P-19 this build can reach, the limits, and the plain-words text of every
//!   read error code.
//! * [`template_step`]: step 2, choose a template. The ranked matches of the library's templates,
//!   saved mappings recognised or made for another file shape, and the margin rule that decides
//!   whether anything is pre-selected (mockup P-20).
//!
//! * [`map_step`]: step 3, match the columns to the variables. Each variable with its
//!   column, a confidence chip (exact, normalised, alias, from a saved mapping, chosen, none; no
//!   fuzzy level), the problems and fixes, the locale question, saving a mapping and applying a
//!   saved one with its differences shown first (mockup P-21).
//!
//! * [`preview_step`]: step 4, check the labels. The plan's counts, the printer, a paged
//!   row list, the resolved text of every variable of one row and the problems of the rows in plain
//!   words (mockup P-22).
//!
//! * [`run_step`]: step 5, print. The start, the status and rows of a running batch, pause,
//!   continue, stop, retry, the choice after an interrupted run, and a flow's batch that waits for its
//!   Start (mockup P-23). It works from a [`run_step::BatchRef`], so a recent batch opens it directly.
//!
//! Every text that came from a file, the library or a saved mapping is a
//! [`DisplayText`](crate::screens::DisplayText). Nothing here holds a path or a secret.

pub mod data_step;
pub mod job;
pub mod map_step;
pub mod preview_step;
pub mod run_step;
pub mod template_step;

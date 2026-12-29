//! Ordering and suppression rules for one conversion candidate list.
//!
//! `#94` / `#108`-shaped work reads these modules plus evidence and candidate
//! assembly. Lattice search and generated-family synthesis stay out of this
//! directory.

mod coherence;
mod cost;
mod final_particle;
pub(in crate::conversion) mod homophone;
mod initial_word;
pub(in crate::conversion) mod it_terms;
mod quality_gate;
mod tie_break;

pub(in crate::conversion) use coherence::is_kana_fragment_prefix_split;
pub(in crate::conversion) use cost::{connection_cost, numeric_form_cost, synthetic_run_cost};
pub(in crate::conversion) use final_particle::{final_particle_connection, ClosingParticle};
pub(in crate::conversion) use initial_word::{
    function_word_start_cost, noun_covers_reading, ordinal_prefix_cost,
};
pub(in crate::conversion) use tie_break::sort_by_cost;

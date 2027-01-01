//! Hardware inventory of the node.
//!
//! Declares the accelerators this node grants to Ventero (by UUID). Nothing is
//! invented: a GPU absent from the inventory is never used.

pub mod nvidia;

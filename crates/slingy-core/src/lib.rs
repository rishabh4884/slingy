//! Project definitions, task requirements and decisions shared by every interface.
//!
//! Keep planning independent of the host. Given the same declared inputs,
//! observations and policy, the engine should explain the same decision.

#![forbid(unsafe_code)]

pub mod artifact;
pub mod definition;
pub mod git;
pub mod inspection;
pub mod native;

//! State commitment boundary for block execution.

use alloy_primitives::B256;

use crate::env::DerivedBlockEnv;

/// Computes post-state commitments for a block's state changes.
pub trait CommitmentEngine {
    /// State changes produced by an execution engine.
    type StateDiff;
    /// Failure to commit the supplied state changes.
    type Error: core::error::Error + Send + Sync + 'static;

    /// Computes state and message passer commitments.
    fn compute_roots(
        &mut self,
        env: &DerivedBlockEnv,
        state_diff: &Self::StateDiff,
    ) -> Result<CommitmentOutput, Self::Error>;
}

/// State roots produced by a commitment engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitmentOutput {
    /// Post-state root.
    pub state_root: B256,
    /// `L2ToL1MessagePasser` storage root after the block, from Isthmus on, and `None` before.
    ///
    /// A block that leaves the message passer's storage untouched reports its parent's root.
    pub withdrawals_root: Option<B256>,
}

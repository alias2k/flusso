use thiserror::Error;

/// Result alias for sink operations.
pub type Result<T> = std::result::Result<T, SinkError>;

/// Why a sink write failed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SinkError {
    /// Writing to the destination failed (I/O, network, the remote rejecting it).
    #[error("write failed: {0}")]
    Write(String),

    /// The destination kept answering that it was too busy to take the
    /// write, past the sink's own retries (the OpenSearch sink: a `429` or
    /// `503`). A failed write like [`Write`](Self::Write), and the sign that
    /// fewer writes at once would suit the destination.
    #[error("write failed: {0}")]
    Busy(String),

    /// Reading from the destination failed, or its answer can't be used:
    /// nothing was written. The text says what was asked and what came back.
    #[error("{0}")]
    Read(String),

    /// A document could not be serialized for the destination.
    #[error("serialization failed: {0}")]
    Serialize(String),

    /// The index's target is not the one staging named: it was deleted, or
    /// recreated by anyone else, so it does not hold what was written to it.
    #[error("the index's target changed: {0}")]
    TargetChanged(String),

    /// A seed found its new target built but couldn't retire the target it
    /// replaces: the destination blocks that one (issue #479). Nothing was
    /// swapped; the seed can be retried as is once the block is lifted or the
    /// old target is gone.
    #[error("{new} is built, but {old} can't be retired: {block}")]
    RetireBlocked {
        /// The target the seed was making the one readers see.
        new: String,
        /// The target it replaces, which the destination blocks.
        old: String,
        /// What the destination said of the block.
        block: String,
        /// The block lets the old target be deleted (a block that guards
        /// disk space does), so deleting it is a way out beside lifting it.
        deletable: bool,
    },
}

use bark::refresh::{FlushReport, Refusal};

#[derive(Clone, Debug)]
#[boltffi::data]
pub struct RefreshRefusal {
    pub input_vtxo_ids: Vec<String>,
    pub scheduled_height: Option<u32>,
    pub error: String,
}

impl From<&Refusal> for RefreshRefusal {
    fn from(r: &Refusal) -> Self {
        Self {
            input_vtxo_ids: r.inputs.iter().map(ToString::to_string).collect(),
            scheduled_height: r.height.map(Into::into),
            error: format!("{:#}", r.error),
        }
    }
}

#[derive(Clone, Debug)]
#[boltffi::data]
pub struct ExcludedRefreshInput {
    pub vtxo_id: String,
    pub scheduled_height: Option<u32>,
}

#[derive(Clone, Debug)]
#[boltffi::data]
pub struct RefreshCleanupFailure {
    pub round_state_id: u32,
    pub error: String,
}

/// Result of one schedule flush. Check stale and unrefreshable for VTXOs
/// that may need to exit even when the flush itself succeeded.
#[derive(Clone, Debug)]
#[boltffi::data]
pub struct RefreshReport {
    pub submitted: Vec<u32>,
    pub replaced: Vec<u32>,
    pub deferred: Vec<RefreshRefusal>,
    pub excluded: Vec<ExcludedRefreshInput>,
    pub failed: Vec<RefreshRefusal>,
    pub stale: Vec<u32>,
    pub uncovered: Vec<u32>,
    pub unrefreshable: Vec<String>,
    pub cleanup_failed: Vec<RefreshCleanupFailure>,
    pub rounds_disabled: bool,
    pub pass_limit_reached: bool,
}

impl From<&FlushReport> for RefreshReport {
    fn from(r: &FlushReport) -> Self {
        Self {
            submitted: r.submitted.iter().map(|id| id.0).collect(),
            replaced: r.replaced.iter().map(|id| id.0).collect(),
            deferred: r.deferred.iter().map(Into::into).collect(),
            excluded: r
                .excluded
                .iter()
                .map(|(id, height)| ExcludedRefreshInput {
                    vtxo_id: id.to_string(),
                    scheduled_height: height.map(Into::into),
                })
                .collect(),
            failed: r.failed.iter().map(Into::into).collect(),
            stale: r.stale.iter().map(|id| id.0).collect(),
            uncovered: r.uncovered.iter().map(|id| id.0).collect(),
            unrefreshable: r.unrefreshable.iter().map(ToString::to_string).collect(),
            cleanup_failed: r
                .cleanup_failed
                .iter()
                .map(|(id, error)| RefreshCleanupFailure {
                    round_state_id: id.0,
                    error: format!("{error:#}"),
                })
                .collect(),
            rounds_disabled: r.rounds_disabled,
            pass_limit_reached: r.pass_limit_reached,
        }
    }
}

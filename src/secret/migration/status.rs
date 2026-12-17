use grammers_secret_chat::error::Error as SecretError;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustodyUpgradeRefusal {
    SnapshotUnverified,
    GapProvenanceMissing,
    InvalidLegacyMetadata,
    InvalidMigrationLock,
    CustodyUnavailable,
}

impl std::fmt::Display for CustodyUpgradeRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SnapshotUnverified => {
                "The pre-upgrade secret-chat snapshot could not be verified"
            }
            Self::GapProvenanceMissing => "Two-key buffered gaps lack authenticated key provenance",
            Self::InvalidLegacyMetadata => "Secret-chat legacy metadata is invalid",
            Self::InvalidMigrationLock => {
                "Secret-chat migration lock must be empty, regular and inactive"
            }
            Self::CustodyUnavailable => "Secret-chat custody is unavailable",
        })
    }
}

impl std::error::Error for CustodyUpgradeRefusal {}

impl CustodyUpgradeRefusal {
    fn code(self) -> &'static str {
        match self {
            Self::SnapshotUnverified => "snapshot_unverified",
            Self::GapProvenanceMissing => "gap_provenance_missing",
            Self::InvalidLegacyMetadata => "invalid_legacy_metadata",
            Self::InvalidMigrationLock => "invalid_migration_lock",
            Self::CustodyUnavailable => "custody_unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum CustodyUpgrade {
    NotApplicable,
    Ready { snapshot: bool },
    Fresh,
    Blocked(CustodyUpgradeRefusal),
}

impl CustodyUpgrade {
    pub fn blocked(error: &anyhow::Error) -> Self {
        Self::Blocked(
            error
                .downcast_ref::<CustodyUpgradeRefusal>()
                .copied()
                .unwrap_or(CustodyUpgradeRefusal::CustodyUnavailable),
        )
    }

    pub fn json(self) -> Value {
        let (state, snapshot, reason) = match self {
            Self::NotApplicable => ("not_applicable", "none", None),
            Self::Ready { snapshot: true } => ("ready", "verified", None),
            Self::Ready { snapshot: false } => ("ready", "none", None),
            Self::Fresh => ("fresh", "none", None),
            Self::Blocked(reason) => ("blocked", "none", Some(reason.code())),
        };
        json!({"backend_crate":"grammers-secret-chat","backend_version":grammers_secret_chat::VERSION,"state":state,"snapshot":snapshot,"reason":reason})
    }
}

pub(crate) fn custody_startup_error(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<CustodyUpgradeRefusal>().is_some() {
        error
    } else {
        error.context(CustodyUpgradeRefusal::CustodyUnavailable)
    }
}

pub(super) fn open_error(error: SecretError) -> anyhow::Error {
    if matches!(error, SecretError::InvalidState) {
        // The pinned library uses the same error for provenance and other state validation.
        anyhow::Error::new(error).context(
            "Authenticated secret-chat state is invalid; check buffered-gap key provenance and stored invariants",
        )
    } else {
        error.into()
    }
}

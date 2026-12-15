//! Copyright (c) Scott A Dixon
//!
//! The refusals Clerkenwell's filesystem operations declare, each under its category. A code is
//! the reason code Clerkenwell names the refusal with, carried unchanged.

use clerkenwell_fs_kernel::KernelError;
use clerkenwell_operations::{Category, Dispatch, Refusal};

/// Another engine holds the workspace.
pub const WORKSPACE_HELD: &str = clerkenwell_fs_kernel::reason_codes::WORKSPACE_HELD;

/// No upgrade is registered under the requested id.
pub const UPGRADE_UNKNOWN: &str = "upgrade_unknown";

/// A document no longer holds what the upgrade read, or what a preview reported.
pub const UPGRADE_STALE: &str = clerkenwell_fs_upgrades::reason_codes::UPGRADE_STALE;

/// An upgrade a journal authorises is still to finish.
pub const UPGRADE_PENDING: &str = "upgrade_pending";

/// Two documents an upgrade changes differ only in case, so a file system that folds case
/// holds them as one.
pub const UPGRADE_PATHS_COLLIDE: &str =
    clerkenwell_fs_upgrades::reason_codes::UPGRADE_PATHS_COLLIDE;

/// A product's upgrade could not upgrade a document.
pub const UPGRADE_FAILED: &str = "upgrade_failed";

/// A document is in a format newer than this engine knows.
pub const DOCUMENT_NEWER: &str = "document_newer";

/// The workspace or the engine's journals could not be read or written.
pub const WORKSPACE_FAILURE: &str = "workspace_failure";

/// The refusal codes declared by filesystem operations.
pub const ALL: &[&str] = &[
    WORKSPACE_HELD,
    UPGRADE_UNKNOWN,
    UPGRADE_STALE,
    UPGRADE_PENDING,
    UPGRADE_PATHS_COLLIDE,
    UPGRADE_FAILED,
    DOCUMENT_NEWER,
    WORKSPACE_FAILURE,
];

/// The category declared for a refusal code.
pub fn category(code: &str) -> Option<Category> {
    Some(match code {
        WORKSPACE_HELD => Category::Unavailable,
        UPGRADE_UNKNOWN => Category::NotFound,
        UPGRADE_STALE => Category::Conflict,
        UPGRADE_PENDING => Category::Conflict,
        UPGRADE_PATHS_COLLIDE => Category::Conflict,
        UPGRADE_FAILED => Category::Internal,
        DOCUMENT_NEWER => Category::Conflict,
        WORKSPACE_FAILURE => Category::Internal,
        _ => return None,
    })
}

/// A completed refusal with `code` under its declared category.
pub(crate) fn refusal(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal::new(
        code,
        category(code).expect("Clerkenwell declares its own codes"),
        message,
    )
}

/// The refusal `error` reports. A [`KernelError`] with a reason Clerkenwell declares keeps its
/// code, and its data as the details; anything else is [`WORKSPACE_FAILURE`], with `dispatch`.
pub(crate) fn from_error(error: anyhow::Error, dispatch: Dispatch) -> Refusal {
    let kernel = error.downcast_ref::<KernelError>();
    let declared = kernel.and_then(|kernel| {
        let code = ALL
            .iter()
            .find(|code| kernel.reason_code() == Some(**code))?;
        Some((*code, kernel))
    });
    let Some((code, kernel)) = declared else {
        return refusal(WORKSPACE_FAILURE, format!("{error:#}")).with_dispatch(dispatch);
    };
    let mut refused = refusal(code, kernel.message.clone());
    refused.details = kernel.data.clone();
    match code {
        WORKSPACE_HELD => {
            refused.retryable = true;
            refused.with_dispatch(Dispatch::NotDispatched)
        }
        UPGRADE_STALE => {
            refused.retryable = true;
            refused
        }
        _ => refused,
    }
}

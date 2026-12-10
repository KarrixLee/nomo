//! Start at login on macOS (NOM-341): `SMAppService.mainApp`, so System Settings > General > Login Items lists
//! the app by its own name ("Nomo Desktop", not the Developer ID's) and no `LaunchAgent` plist exists anywhere.
//! The rule of when to add or remove it is `login_item`'s; this is only the OS side.
//!
//! Through smappservice-rs, whose `unsafe` calls into objc2-service-management stay inside the crate (owner
//! decision, 2026-12-11), so ours stays `deny(unsafe_code)`. Only the app bundle's own companion has one: never
//! a copy run from the disk image or a translocated path, never a build outside a bundle
//! ([`login_item::macos_bundled_companion`]), and not on macOS 12 (`SMAppService` is macOS 13+).

use std::io;

use nomo::base::paths::StatePaths;
use nomo::desktop::login_item::{self, AppServiceStatus, LoginItemOs, OsState};
use smappservice_rs::{ServiceManagementError, ServiceStatus, ServiceType};

pub struct AppService {
    service: smappservice_rs::AppService,
    /// Nomo's record tells the user's "off" apart from a first approval ([`login_item::app_service_state`]).
    paths: StatePaths,
}

impl AppService {
    /// The login item for THIS companion, only when it runs from an installed app bundle on macOS 13 or later.
    pub fn for_bundled_companion(paths: &StatePaths) -> Option<Self> {
        if !objc2::available!(macos = 13.0) {
            return None;
        }
        // Resolved, so a link to an app on a disk image counts as the disk image.
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .ok()?;
        if !login_item::macos_bundled_companion(&exe) {
            return None;
        }
        Some(AppService {
            service: smappservice_rs::AppService::new(ServiceType::MainApp),
            // Its own copy: the keeper and the icon each own one (`Box<dyn LoginItemOs>` lives as long as the icon).
            paths: paths.clone(),
        })
    }

    fn status(&self) -> AppServiceStatus {
        match self.service.status() {
            ServiceStatus::NotRegistered => AppServiceStatus::NotRegistered,
            ServiceStatus::Enabled => AppServiceStatus::Enabled,
            ServiceStatus::RequiresApproval => AppServiceStatus::RequiresApproval,
            ServiceStatus::NotFound => AppServiceStatus::NotFound,
        }
    }
}

impl LoginItemOs for AppService {
    fn state(&self) -> OsState {
        login_item::app_service_state(self.status(), &self.paths)
    }

    /// Switched off in System Settings (still listed there); an item removed from the list is gone instead.
    fn switched_off(&self) -> bool {
        login_item::app_service_switched_off(self.status(), &self.paths)
    }

    fn register(&mut self) -> io::Result<()> {
        match self.service.register() {
            Ok(()) | Err(ServiceManagementError::AlreadyRegistered) => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }

    /// Already gone (not listed) is `NotFound`, read from the status before any call: the crate decodes
    /// `NSError.code` without its domain, so an error code alone cannot say "already gone" safely.
    fn unregister(&mut self) -> io::Result<()> {
        if matches!(
            self.status(),
            AppServiceStatus::NotRegistered | AppServiceStatus::NotFound
        ) {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.service.unregister().map_err(io_error)
    }
}

/// `JobNotFound` from unregister is an item already gone, which the rule counts as done (`NotFound`).
fn io_error(e: ServiceManagementError) -> io::Error {
    let kind = match e {
        ServiceManagementError::JobNotFound => io::ErrorKind::NotFound,
        ServiceManagementError::LaunchDeniedByUser
        | ServiceManagementError::AuthorizationFailure => io::ErrorKind::PermissionDenied,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, e)
}

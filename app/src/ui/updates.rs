use super::{any_ref, Delegate};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::runtime::AnyObject;
use objc2::{sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSWorkspace};
use objc2_foundation::{
    MainThreadMarker, NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest,
    NSObjectNSDelayedPerforming, NSString, NSTimer, NSURLResponse, NSURLSession,
    NSURLSessionConfiguration, NSURL,
};
use semver::Version;
use serde_json::Value;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASE_API: &str = "https://api.github.com/repos/acolgecen/Editable/releases/latest";
const RELEASE_PAGE: &str = "https://github.com/acolgecen/Editable/releases/tag/";
const CHECK_INTERVAL: f64 = 24.0 * 60.0 * 60.0;
const REQUEST_TIMEOUT: f64 = 15.0;

#[derive(Debug)]
struct Release {
    version: Version,
    tag: String,
}

type UpdateResult = Result<Option<Release>, &'static str>;

#[derive(Default)]
pub(super) struct UpdateState {
    check: UpdateCheck,
    last_announced_version: Option<Version>,
}

#[derive(Default)]
enum UpdateCheck {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    Ready {
        manual: bool,
        result: UpdateResult,
    },
}

impl Delegate {
    pub(super) fn start_automatic_update_checks(&self) {
        // The app delegate and main run loop both live until the app exits.
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                CHECK_INTERVAL,
                any_ref(self),
                sel!(checkForUpdatesAutomatically:),
                None,
                true,
            )
        };
        timer.setTolerance(60.0);
        self.request_update_check(false);
    }

    pub(super) fn manual_update_check_pending(&self) -> bool {
        matches!(
            self.ivars().update_state.borrow().check,
            UpdateCheck::Checking { manual: true } | UpdateCheck::Ready { manual: true, .. }
        )
    }

    pub(super) fn request_update_check(&self, manual: bool) {
        {
            let mut state = self.ivars().update_state.borrow_mut();
            match &mut state.check {
                UpdateCheck::Idle => state.check = UpdateCheck::Checking { manual },
                UpdateCheck::Checking { manual: requested }
                | UpdateCheck::Ready {
                    manual: requested, ..
                } => {
                    *requested |= manual;
                    return;
                }
            }
        }

        let url =
            NSURL::URLWithString(&NSString::from_str(RELEASE_API)).expect("valid release API URL");
        let request = NSMutableURLRequest::requestWithURL(&url);
        request.setValue_forHTTPHeaderField(
            Some(&NSString::from_str("application/vnd.github+json")),
            &NSString::from_str("Accept"),
        );
        request.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(concat!(
                "Editable/",
                env!("CARGO_PKG_VERSION")
            ))),
            &NSString::from_str("User-Agent"),
        );
        let config = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        config.setTimeoutIntervalForRequest(REQUEST_TIMEOUT);
        config.setTimeoutIntervalForResource(REQUEST_TIMEOUT);
        let session = NSURLSession::sessionWithConfiguration(&config);
        let completion = RcBlock::new(
            |data: *mut NSData, response: *mut NSURLResponse, error: *mut NSError| {
                // NSURLSession keeps the callback arguments alive for the duration of this call.
                let result = if error.is_null() {
                    release_from_response(unsafe { data.as_ref() }, unsafe { response.as_ref() })
                } else {
                    Err("Check your internet connection and try again.")
                };
                DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("running on the main queue");
                    let app = NSApplication::sharedApplication(mtm);
                    if let Some(delegate) = app.delegate() {
                        let object: &AnyObject = delegate.as_ref();
                        if let Some(delegate) = object.downcast_ref::<Delegate>() {
                            delegate.finish_update_check(result);
                        }
                    }
                });
            },
        );
        // The completion captures no AppKit objects and only sends a Rust result to the main queue.
        let task = unsafe { session.dataTaskWithRequest_completionHandler(&request, &completion) };
        task.resume();
        session.finishTasksAndInvalidate();
    }

    fn finish_update_check(&self, result: UpdateResult) {
        let mut state = self.ivars().update_state.borrow_mut();
        let UpdateCheck::Checking { manual } = state.check else {
            return;
        };
        let unannounced_release =
            result
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .is_some_and(|release| {
                    state
                        .last_announced_version
                        .as_ref()
                        .is_none_or(|last| release.version.cmp_precedence(last).is_gt())
                });
        state.check = if manual || unannounced_release {
            UpdateCheck::Ready { manual, result }
        } else {
            UpdateCheck::Idle
        };
        drop(state);
        self.schedule_update_alert();
    }

    pub(super) fn schedule_update_alert(&self) {
        if matches!(
            self.ivars().update_state.borrow().check,
            UpdateCheck::Ready { .. }
        ) {
            // The default run-loop mode waits for any open modal dialog to close.
            unsafe {
                self.performSelector_withObject_afterDelay(sel!(presentUpdateAlert:), None, 0.0)
            };
        }
    }

    pub(super) fn present_update_alert(&self) {
        let mtm = self.mtm();
        if !NSApplication::sharedApplication(mtm).isActive() {
            return;
        }
        let result = {
            let mut state = self.ivars().update_state.borrow_mut();
            if !matches!(state.check, UpdateCheck::Ready { .. }) {
                return;
            }
            let UpdateCheck::Ready { result, .. } = std::mem::take(&mut state.check) else {
                unreachable!();
            };
            if let Ok(Some(release)) = &result {
                state.last_announced_version = Some(release.version.clone());
            }
            result
        };

        let alert = NSAlert::new(mtm);
        match result {
            Ok(Some(release)) => {
                alert.setMessageText(&NSString::from_str(&format!(
                    "Editable {} is available",
                    release.version
                )));
                alert.setInformativeText(&NSString::from_str(
                    "Open the GitHub release page to download the update.",
                ));
                alert.addButtonWithTitle(&NSString::from_str("Open Release Page"));
                alert.addButtonWithTitle(&NSString::from_str("Later"));
                if alert.runModal() == NSAlertFirstButtonReturn {
                    let url = NSURL::URLWithString(&NSString::from_str(&format!(
                        "{RELEASE_PAGE}{}",
                        release.tag
                    )))
                    .expect("a version tag forms a valid release URL");
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
            }
            Ok(None) => {
                alert.setMessageText(&NSString::from_str("Editable is up to date"));
                alert.setInformativeText(&NSString::from_str(&format!(
                    "You’re running Editable {APP_VERSION}."
                )));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.runModal();
            }
            Err(message) => {
                alert.setAlertStyle(NSAlertStyle::Warning);
                alert.setMessageText(&NSString::from_str("Couldn’t check for updates"));
                alert.setInformativeText(&NSString::from_str(message));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.runModal();
            }
        }
    }
}

fn release_from_response(data: Option<&NSData>, response: Option<&NSURLResponse>) -> UpdateResult {
    let status = response
        .and_then(|response| response.downcast_ref::<NSHTTPURLResponse>())
        .map(NSHTTPURLResponse::statusCode);
    if status != Some(200) {
        return Err("GitHub couldn’t provide the latest release. Try again later.");
    }
    let data = data.ok_or("GitHub returned an empty release response.")?;
    let current = Version::parse(APP_VERSION).expect("Cargo package version is valid semver");
    newer_release(&data.to_vec(), &current)
}

fn newer_release(json: &[u8], current: &Version) -> UpdateResult {
    let invalid_release = "GitHub returned an unrecognized release version.";
    let release: Value = serde_json::from_slice(json).map_err(|_| invalid_release)?;
    let tag = release["tag_name"].as_str().ok_or(invalid_release)?;
    let version = tag
        .strip_prefix("v.")
        .or_else(|| tag.strip_prefix('v'))
        .unwrap_or(tag);
    let version = Version::parse(version).map_err(|_| invalid_release)?;
    if version.pre.is_empty() && version.cmp_precedence(current).is_gt() {
        Ok(Some(Release {
            version,
            tag: tag.to_owned(),
        }))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_release_uses_semver_precedence() {
        let current = Version::new(1, 9, 0);
        let release = newer_release(br#"{"tag_name":"v1.10.0"}"#, &current)
            .unwrap()
            .unwrap();
        assert_eq!(release.version, Version::new(1, 10, 0));
        assert_eq!(release.tag, "v1.10.0");

        for tag in ["1.8.0", "v1.9.0", "v1.9.0+build.2", "v2.0.0-rc.1"] {
            let json = format!(r#"{{"tag_name":"{tag}"}}"#);
            assert!(
                newer_release(json.as_bytes(), &current).unwrap().is_none(),
                "{tag}"
            );
        }

        assert!(newer_release(br#"{"tag_name":"v.2.0.0"}"#, &current)
            .unwrap()
            .is_some());
    }

    #[test]
    fn malformed_release_metadata_is_an_error() {
        let current = Version::new(1, 1, 0);
        for json in ["", "{}", r#"{"tag_name":"v2.0.0/extra"}"#] {
            assert!(newer_release(json.as_bytes(), &current).is_err());
        }
    }
}

//! The Chrome argument list (ADR 0011 section 2), the one place it is written.
//!
//! The list is committed twice on purpose: here as a constant and in `chrome-args.txt`. The unit test
//! compares the two exactly, so an added, removed, altered or dash-less entry fails it. The runtime check
//! of `/proc/<pid>/cmdline` (see [`crate::browser`]) compares against [`chrome_args`] too.

use std::path::Path;

use crate::error::{Error, escape_controls};
use crate::procfs::split_cmdline;

/// Stands for the per-browser profile directory in [`CHROME_ARGS`].
pub(crate) const PROFILE_PLACEHOLDER: &str = "{PROFILE}";

/// The catch-all resolver rule: every host except `127.0.0.1` is unresolvable.
pub(crate) const HOST_RESOLVER_ARG: &str =
    "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1";
/// Proxies off.
pub(crate) const NO_PROXY_ARG: &str = "--no-proxy-server";
/// No component updater (it would fetch from the network).
pub(crate) const NO_COMPONENT_UPDATE_ARG: &str = "--disable-component-update";

/// The safety switches every Chrome process the harness starts carries, the `--version` run included.
pub(crate) const SAFETY_ARGS: [&str; 3] =
    [HOST_RESOLVER_ARG, NO_PROXY_ARG, NO_COMPONENT_UPDATE_ARG];

/// The normative list, in order. `{PROFILE}` is substituted by [`chrome_args`].
pub(crate) const CHROME_ARGS: &[&str] = &[
    // harness safety and transport
    "--headless=new",
    "--user-data-dir={PROFILE}",
    "--remote-debugging-pipe",
    HOST_RESOLVER_ARG,
    NO_PROXY_ARG,
    NO_COMPONENT_UPDATE_ARG,
    // defaults that chromiumoxide passed in the M1 measurements, minus three
    "--disable-background-networking",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-sync",
    "--metrics-recording-only",
    "--disable-prompt-on-repost",
    "--disable-background-timer-throttling",
    "--disable-hang-monitor",
    "--mute-audio",
    "--disable-renderer-backgrounding",
    "--hide-scrollbars",
    "--disable-default-apps",
    "--enable-automation",
    "--use-mock-keychain",
    "--no-first-run",
    "--disable-dev-shm-usage",
    "--disable-extensions",
    "--disable-breakpad",
    "--enable-blink-features=IdleDetection",
    "--disable-backgrounding-occluded-windows",
    "--disable-ipc-flooding-protection",
    "--password-store=basic",
    "--noerrdialogs",
    "--ozone-platform=headless",
    "--ozone-override-screen-size=800,600",
    "--use-angle=swiftshader-webgl",
    "--disable-features=TranslateUI,MediaRouter,WebRtcHideLocalIpsWithMdns,IsolateSandboxedIframes,FedCm,WebPayments,ServiceWorkerPaymentApps",
    // determinism (section 5)
    "--force-device-scale-factor=1",
    "--font-render-hinting=none",
    "--force-color-profile=srgb",
    "--disable-lcd-text",
    "--disable-gpu",
    "--disable-smooth-scrolling",
    "--run-all-compositor-stages-before-draw",
    "--lang=en-US",
    "about:blank",
];

/// The argument vector for a Chrome whose profile directory is `profile`.
///
/// # Errors
///
/// [`Error::NonUtf8Path`] when `profile` is not valid UTF-8: a lossy conversion would point Chrome at a
/// different directory without a word.
pub(crate) fn chrome_args(profile: &Path) -> Result<Vec<String>, Error> {
    let profile = profile
        .to_str()
        .ok_or_else(|| Error::NonUtf8Path(profile.to_path_buf()))?;
    Ok(CHROME_ARGS
        .iter()
        .map(|a| a.replace(PROFILE_PLACEHOLDER, profile))
        .collect())
}

/// The arguments of the `--version` run: the safety switches, then `--version`.
pub(crate) fn version_args() -> Vec<String> {
    SAFETY_ARGS
        .iter()
        .map(|a| (*a).to_owned())
        .chain(std::iter::once("--version".to_owned()))
        .collect()
}

/// Compares `argv[1..]` of `/proc/<pid>/cmdline` with `expected` exactly (the same comparison as the unit
/// test of the argument list: no presence check, no filter).
pub(crate) fn compare_cmdline(raw: &[u8], expected: &[String]) -> Result<(), Error> {
    let argv = split_cmdline(raw);
    let found: Vec<String> = argv
        .iter()
        .skip(1)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let longest = found.len().max(expected.len());
    for index in 0..longest {
        if found.get(index) != expected.get(index) {
            return Err(Error::CommandLineMismatch {
                index,
                // The running command line is not ours to print raw (a terminal escape in an argument).
                expected: expected.get(index).map(|a| escape_controls(a)),
                found: found.get(index).map(|a| escape_controls(a)),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "args_tests.rs"]
mod tests;

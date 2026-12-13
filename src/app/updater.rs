//! Updates from the project's GitHub releases: checks once a day; a newer release is downloaded,
//! checked against the release key's signature, unpacked, swapped in and restarted. curl, ditto
//! and codesign do the heavy lifting in their own processes, so no networking code ever loads into
//! Crumb itself.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::ffi::CStr;
use core::ptr;

use crumb::json;
use crumb::os::{RENAME_SWAP, c_path, getpid, renamex_np};
use crumb::proc::{run_process, spawn_detached};
use crumb::version::is_newer_version;

use crate::defaults::{self, Key};
use crate::sys::cg::*;
use crate::sys::dispatch::{QOS_CLASS_UTILITY, Queue};
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{app, delegate};

const ASSET_NAME: &str = "Crumb.zip";
const CHECK_INTERVAL: f64 = 24.0 * 60.0 * 60.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    UpToDate,
    Installed,
    Failed,
}

/// Runs a tool and returns its exit status and standard output.
fn run(tool: &CStr, arguments: &[&str], timeout_ms: i32) -> (i32, Vec<u8>) {
    let owned: Vec<Vec<u8>> = arguments.iter().map(|a| c_path(a)).collect();
    let mut args: Vec<&CStr> = Vec::with_capacity(owned.len() + 1);
    args.push(tool);
    for a in &owned {
        match CStr::from_bytes_with_nul(a) {
            Ok(a) => args.push(a),
            Err(_) => return (-1, Vec::new()), // an argument with a NUL in it
        }
    }
    let result = run_process(tool, &args, &[], timeout_ms, 8 << 20);
    (result.status, result.out)
}

/// True when `signature` is the release key's ECDSA P-256 signature (DER, SHA-256) of `data`.
fn signed_by_release(data: Id, signature: Id, public_key: &str) -> bool {
    unsafe {
        let key_text = ns_string(public_key);
        let raw: Id = msg![cls!(NSData), alloc];
        let raw: Id = msg![raw, initWithBase64EncodedString: key_text.id(), options: 0usize];
        let Some(raw) = Obj::from_owned(raw) else { return false };
        let raw_length: usize = msg![raw, length];
        let signature_length: usize = msg![signature, length];
        if raw_length != 65 || signature_length == 0 {
            return false;
        }
        let bits = CFRef::adopt(cf_number_i64(256));
        let attributes = CFRef::adopt(cf_dictionary(&[
            (kSecAttrKeyType.cast(), kSecAttrKeyTypeECSECPrimeRandom.cast()),
            (kSecAttrKeyClass.cast(), kSecAttrKeyClassPublic.cast()),
            (kSecAttrKeySizeInBits.cast(), bits.get().cast_const()),
        ]));
        let key = CFRef::adopt(SecKeyCreateWithData(raw.id().cast(), attributes.get(), ptr::null_mut()));
        if key.is_null() {
            return false;
        }
        SecKeyVerifySignature(
            key.get(),
            kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
            data.cast(),
            signature.cast(),
            ptr::null_mut(),
        )
    }
}

#[repr(C)]
struct OperatingSystemVersion {
    major: isize,
    minor: isize,
    patch: isize,
}

fn info_string(info: Id, key: Id) -> Option<String> {
    unsafe {
        let value: Id = msg![info, objectForKey: key];
        if value.is_null() {
            return None;
        }
        let is_string: bool = msg![value, isKindOfClass: cls!(NSString)];
        is_string.then(|| rust_string(value))
    }
}

/// Whether this Mac's macOS is new enough for a bundle (its LSMinimumSystemVersion).
fn runs_here(info: Id) -> bool {
    let Some(minimum) = info_string(info, nsstr!("LSMinimumSystemVersion")) else { return true };
    let parts: Vec<isize> = minimum.split('.').filter(|p| !p.is_empty()).map(|p| p.parse().unwrap_or(0)).collect();
    let part = |i: usize| parts.get(i).copied().unwrap_or(0);
    let version = OperatingSystemVersion { major: part(0), minor: part(1), patch: part(2) };
    unsafe {
        let process: Id = msg![cls!(NSProcessInfo), processInfo];
        msg![process, isOperatingSystemAtLeastVersion: version]
    }
}

struct Source {
    api: String,        // the latest-release URL
    public_key: String, // base64 of the release key
    https_only: bool,   // tests point Crumb at local files
}

fn remove(path: &str) {
    unsafe {
        let manager: Id = msg![cls!(NSFileManager), defaultManager];
        let path = ns_string(path);
        let _: bool = msg![manager, removeItemAtPath: path.id(), error: ptr::null_mut::<Id>()];
    }
}

fn update(source: &Source, current: &str, bundle_path: &str, identifier: &str) -> (Outcome, String) {
    let failed = |text: &str| (Outcome::Failed, String::from(text));
    let secure: &[&str] = if source.https_only { &["--proto", "=https", "--proto-redir", "=https"] } else { &[] };
    let mut arguments: Vec<&str> = secure.to_vec();
    arguments.extend_from_slice(&[
        "-fsSL",
        "--max-time",
        "20",
        "-H",
        "Accept: application/vnd.github+json",
        "-A",
        "Crumb",
        &source.api,
    ]);
    let (status, body) = run(c"/usr/bin/curl", &arguments, 60_000);
    let release = if status == 0 { json::parse(&body) } else { None };
    let Some(release) = release.filter(json::Value::is_object) else { return failed("Couldn't check for updates.") };
    let json::Value::String(tag) = &release["tag_name"] else { return failed("Couldn't check for updates.") };
    if !is_newer_version(tag, current) {
        return (Outcome::UpToDate, String::from("Crumb is up to date."));
    }
    let mut download = None;
    let mut signature_url = None;
    for asset in release["assets"].items() {
        let (json::Value::String(name), json::Value::String(url)) = (&asset["name"], &asset["browser_download_url"]) else {
            continue;
        };
        if name == ASSET_NAME {
            download = Some(url.clone());
        }
        if *name == format!("{ASSET_NAME}.sig") {
            signature_url = Some(url.clone());
        }
    }
    let (Some(download), Some(signature_url)) = (download, signature_url) else {
        return failed("The new version has no download yet.");
    };

    // A folder on the same volume as Crumb, so the new version can be swapped in.
    let folder = unsafe {
        let manager: Id = msg![cls!(NSFileManager), defaultManager];
        let bundle = ns_string(bundle_path);
        let near: Id = msg![cls!(NSURL), fileURLWithPath: bundle.id()];
        let scratch: Id = msg![
            manager,
            URLForDirectory: crate::sys::appkit::NS_ITEM_REPLACEMENT_DIRECTORY,
            inDomain: crate::sys::appkit::NS_USER_DOMAIN_MASK,
            appropriateForURL: near,
            create: true,
            error: ptr::null_mut::<Id>(),
        ];
        if scratch.is_null() {
            return failed("Crumb can't update itself in this folder.");
        }
        rust_string(msg![scratch, path])
    };
    let fail = |text: &str| {
        remove(&folder);
        (Outcome::Failed, String::from(text))
    };
    let zip = format!("{folder}/Crumb.zip");
    let signature = format!("{folder}/Crumb.zip.sig");
    let unpacked = format!("{folder}/new");
    let fetch = |output: &str, url: &str| {
        let mut all: Vec<&str> = secure.to_vec();
        all.extend_from_slice(&["-fsSL", "--max-time", "600", "-A", "Crumb", "-o", output, url]);
        run(c"/usr/bin/curl", &all, 900_000).0 == 0
    };
    if !fetch(&zip, &download) {
        return fail("Couldn't download the update.");
    }
    let verified = fetch(&signature, &signature_url)
        && unsafe {
            let zip_path = ns_string(&zip);
            let archive: Id = msg![
                cls!(NSData),
                dataWithContentsOfFile: zip_path.id(),
                options: 1usize, // NSDataReadingMappedIfSafe
                error: ptr::null_mut::<Id>(),
            ];
            let signature_path = ns_string(&signature);
            let signed: Id = msg![cls!(NSData), dataWithContentsOfFile: signature_path.id()];
            !archive.is_null() && !signed.is_null() && signed_by_release(archive, signed, &source.public_key)
        };
    if !verified {
        return fail("The download isn't signed by Crumb's release key.");
    }

    let unzipped = run(c"/usr/bin/ditto", &["-x", "-k", &zip, &unpacked], 600_000).0 == 0;
    let app = format!("{unpacked}/Crumb.app");
    let (version, info_ok, runs) = unsafe {
        let plist = ns_string(&format!("{app}/Contents/Info.plist"));
        let info: Id = msg![cls!(NSDictionary), alloc];
        let info: Id = msg![info, initWithContentsOfFile: plist.id()];
        let info = Obj::from_owned(info);
        match info {
            Some(info) => {
                let same = info_string(info.id(), nsstr!("CFBundleIdentifier")).as_deref() == Some(identifier);
                let version = info_string(info.id(), nsstr!("CFBundleShortVersionString"));
                (version, same, runs_here(info.id()))
            }
            None => (None, false, true),
        }
    };
    let Some(version) = version.filter(|v| unzipped && info_ok && is_newer_version(v, current)) else {
        return fail("The download isn't a newer Crumb.");
    };
    if !runs {
        return fail(&format!("Crumb {version} needs a newer version of macOS."));
    }
    if run(c"/usr/bin/codesign", &["--verify", "--deep", "--strict", &app], 600_000).0 != 0 {
        return fail("The download is damaged.");
    }

    // Swap the old and new bundles in one step; the running copy keeps working from memory until
    // the restart.
    let swapped =
        unsafe { renamex_np(c_path(&app).as_ptr().cast(), c_path(bundle_path).as_ptr().cast(), RENAME_SWAP) } == 0;
    if !swapped {
        return fail("Crumb can't replace itself in this folder.");
    }
    remove(&folder);
    (Outcome::Installed, format!("Updated to {version}. Restarting…"))
}

/// A report to show on the settings page, called on the main thread.
type Report = Box<dyn FnOnce(&str) + Send>;

pub struct Updater {
    api: Option<String>,
    public_key: Option<String>,
    local_test: bool,
    busy: Cell<bool>,
    timer: ObjCell,
}

impl Updater {
    pub fn new() -> Updater {
        let key = delegate::info_value("CrumbUpdateKey").filter(|k| !k.is_empty());
        let mut api = None;
        let mut local_test = false;
        let override_url = unsafe {
            let value = crumb::os::getenv(c"CRUMB_UPDATE_URL".as_ptr());
            if value.is_null() { None } else { CStr::from_ptr(value).to_str().ok().map(String::from) }
        };
        if let Some(url) = override_url.filter(|u| !u.is_empty()) {
            api = Some(url); // for tests: a local release, still checked against the release key
            local_test = true;
        } else if let Some(repository) = delegate::info_value("CrumbRepository") {
            if repository.split('/').filter(|p| !p.is_empty()).count() == 2 {
                api = Some(format!("https://api.github.com/repos/{repository}/releases/latest"));
            }
        }
        if key.is_none() {
            api = None; // a build without the release key can't trust any download
        }
        Updater { api, public_key: key, local_test, busy: Cell::new(false), timer: ObjCell::new() }
    }

    /// False when the build can't verify updates.
    pub fn available(&self) -> bool {
        self.api.is_some()
    }

    pub fn start(&self) {
        if self.api.is_none() {
            return;
        }
        unsafe {
            let timer: Id = msg![
                cls!(NSTimer),
                timerWithTimeInterval: 6.0f64 * 60.0 * 60.0,
                target: app().delegate.id(),
                selector: sel!("updateTimer:"),
                userInfo: NIL,
                repeats: true,
            ];
            call![timer, setTolerance: 15.0f64 * 60.0];
            let run_loop: Id = msg![cls!(NSRunLoop), mainRunLoop];
            call![run_loop, addTimer: timer, forMode: crate::sys::appkit::NSRunLoopCommonModes];
            self.timer.set(Obj::from_borrowed(timer));
        }
        Queue::main().run_after(30.0, || app().updater.check_if_due());
    }

    pub fn check_if_due(&self) {
        if !defaults::bool(Key::CheckForUpdates) {
            return;
        }
        if now() - defaults::double(Key::LastUpdateCheck) < CHECK_INTERVAL {
            return;
        }
        self.check(None);
    }

    pub fn check_now(&self, report: impl FnOnce(&str) + Send + 'static) {
        self.check(Some(Box::new(report)));
    }

    fn check(&self, report: Option<Report>) {
        let (Some(api), Some(public_key)) = (&self.api, &self.public_key) else {
            if let Some(report) = report {
                report("Updates aren't available for this build.");
            }
            return;
        };
        if self.busy.get() {
            if let Some(report) = report {
                report("Already checking…");
            }
            return;
        }
        self.busy.set(true);
        let source = Source { api: api.clone(), public_key: public_key.clone(), https_only: !self.local_test };
        let current = delegate::bundle_version_or("0");
        let path = delegate::bundle_path();
        let identifier = delegate::info_value("CFBundleIdentifier").unwrap_or_default();
        Queue::global(QOS_CLASS_UTILITY).run(move || {
            let (outcome, message) = update(&source, &current, &path, &identifier);
            Queue::main().run(move || {
                let updater = &app().updater;
                updater.busy.set(false);
                // Automatic checks wait a day even after a failure, so a broken release isn't
                // fetched over and over.
                if outcome != Outcome::Failed || report.is_none() {
                    defaults::set_double(Key::LastUpdateCheck, now());
                }
                if let Some(report) = report {
                    report(&message);
                }
                if outcome == Outcome::Installed {
                    updater.restart();
                }
            });
        });
    }

    /// Starts the new version once this one has quit, waiting until the list isn't open.
    fn restart(&self) {
        if app().popup.is_open() {
            Queue::main().run_after(30.0, || app().updater.restart());
            return;
        }
        let pid = unsafe { getpid() };
        let script = format!("while kill -0 {pid} 2>/dev/null; do sleep 0.1; done; /usr/bin/open \"$0\"");
        let script = c_path(&script);
        let bundle = c_path(&delegate::bundle_path());
        let (Ok(script), Ok(bundle)) = (CStr::from_bytes_with_nul(&script), CStr::from_bytes_with_nul(&bundle)) else {
            return;
        };
        if spawn_detached(c"/bin/sh", &[c"/bin/sh", c"-c", script, bundle]) {
            delegate::terminate();
        }
    }
}

/// Seconds since 1970.
fn now() -> f64 {
    unsafe { crumb::os::clock_gettime_nsec_np(0) as f64 / 1e9 } // CLOCK_REALTIME
}


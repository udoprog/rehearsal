//! Getting hold of a WebDriver server the suite can drive.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{Client, Response};
use tokio::runtime::Runtime;

use crate::driver::Engine;

/// Where a fetched driver is kept, relative to the build directory, so that it
/// is covered by the same run lock as everything else a run writes there.
const CACHE: &str = "e2e";

/// Chrome for Testing's index of what it publishes, keyed by
/// `MAJOR.MINOR.BUILD` and answering with the latest patch of each and every
/// download that goes with it.
const INDEX: &str = "https://googlechromelabs.github.io/chrome-for-testing/latest-patch-versions-per-build-with-downloads.json";

/// How long connecting to a download may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a download may go without a byte arriving. How long it takes
/// altogether is not limited, since that is up to the connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How large a driver may be once unpacked, many times what one is.
const DRIVER_LIMIT: u64 = 1 << 30;

/// What Chrome for Testing calls a platform, if it publishes for it at all.
fn platform(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("win64"),
        ("windows", "x86") => Some("win32"),
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("linux", "x86_64") => Some("linux64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        _ => None,
    }
}

/// Where a fetched driver for `engine` that matches the installed browser is,
/// whether or not it is there yet.
///
/// **Named by the browser's build**, so a browser that updates itself to a new
/// build misses the cache and gets a fresh driver, rather than every session
/// failing on a driver that "only supports Chrome version N" until someone
/// deletes it by hand.
pub(crate) fn cached(engine: Engine) -> Result<PathBuf> {
    if engine != Engine::Chrome {
        bail!("{} is never fetched", engine.driver());
    }

    let build = build_of(&chrome_version()?)?;
    Ok(cache_path(&crate::dist::target_dir()?, engine, &build))
}

/// Where the driver for `engine` matching `build` is kept under `target`.
fn cache_path(target: &Path, engine: Engine, build: &str) -> PathBuf {
    let mut name = format!("{}-{build}", engine.driver());

    if cfg!(windows) {
        name.push_str(".exe");
    }

    target.join(CACHE).join(name)
}

/// Fetch a driver for `engine` into [`cached`], and answer where it went.
pub(crate) fn fetch(engine: Engine) -> Result<PathBuf> {
    if engine != Engine::Chrome {
        bail!(
            "{} is not fetched: it drives every version of its browser, so a \
             machine that has the browser needs it installed once and never \
             matched. Install it and put it on PATH.",
            engine.driver()
        );
    }

    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);

    let platform = platform(os, arch).with_context(|| {
        anyhow!(
            "Chrome for Testing publishes no chromedriver for {os} on {arch}. \
             Install one by hand and put it on PATH."
        )
    })?;

    let installed = chrome_version()?;
    let build = build_of(&installed)?;

    tracing::info!("Chrome {installed} is installed; looking for a chromedriver for {build}");

    let at = cache_path(&crate::dist::target_dir()?, engine, &build);

    let downloads = Downloads::new(IDLE_TIMEOUT)?;
    let url = download_url(&downloads, INDEX, platform, &build, &installed)?;
    download(&downloads, &url, engine.driver(), &at)?;

    tracing::info!("chromedriver {installed} is at {}", at.display());

    Ok(at)
}

/// Fetch the archive at `url` and put the `name` it holds at `at`.
fn download(downloads: &Downloads, url: &str, name: &str, at: &Path) -> Result<()> {
    tracing::info!("Fetching {url}");
    extract(&downloads.get(url)?, name, at)
}

/// What everything is fetched with.
///
/// The asynchronous client on a runtime of its own, rather than the blocking
/// client: that one cannot limit the time between reads, only how long a whole
/// download takes, which a slow connection may exceed.
struct Downloads {
    runtime: Runtime,
    client: Client,
}

impl Downloads {
    fn new(idle_timeout: Duration) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("Building the runtime to fetch a driver on")?;

        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(idle_timeout)
            .build()
            .context("Building the client to fetch a driver with")?;

        Ok(Self { runtime, client })
    }

    fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.runtime.block_on(async {
            let body = self
                .client
                .get(url)
                .send()
                .await
                .and_then(Response::error_for_status)
                .with_context(|| anyhow!("Fetching {url}"))?
                .bytes()
                .await
                .with_context(|| anyhow!("Reading {url}"))?;

            Ok(body.into())
        })
    }
}

/// Pull the one file out of the archive and put it where it belongs.
///
/// **Written beside its destination and renamed into place**, executable
/// before it gets there. A run killed part way through (the outer `timeout`
/// is expected to) leaves at most a stray temporary file, never a truncated
/// or non-executable driver at `at` that every later run would take as
/// fetched.
fn extract(archive: &[u8], name: &str, at: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).context("Reading the archive")?;

    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;

        let Some(entry_name) = entry.enclosed_name() else {
            continue;
        };

        let Some(stem) = entry_name.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };

        if stem != name {
            continue;
        }

        let bytes = read_within(&mut entry, DRIVER_LIMIT)?;

        let dir = at.parent().context("the cache has a parent")?;
        fs::create_dir_all(dir).with_context(|| anyhow!("Creating {}", dir.display()))?;

        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{name}-"))
            .tempfile_in(dir)
            .with_context(|| anyhow!("Creating a temporary file in {}", dir.display()))?;

        temp.write_all(&bytes)
            .and_then(|()| temp.as_file().sync_all())
            .with_context(|| anyhow!("Writing {}", temp.path().display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))?;
        }

        temp.persist(at)
            .map_err(|e| e.error)
            .with_context(|| anyhow!("Moving the driver into place at {}", at.display()))?;

        return Ok(());
    }

    bail!("The archive holds no {name}")
}

/// Read `from` to its end, refusing more than `limit` bytes. The size an archive
/// declares is not to be trusted.
fn read_within(from: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    from.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "The driver in the archive is larger than {limit} bytes"
    );
    Ok(bytes)
}

/// Whether this machine has a Chrome at all.
pub(crate) fn chrome_present() -> bool {
    chrome_version().is_ok()
}

/// The version of the Chrome this machine has.
fn chrome_version() -> Result<String> {
    #[cfg(windows)]
    {
        windows_chrome_version()
    }

    #[cfg(not(windows))]
    {
        unix_chrome_version()
    }
}

/// **Read off the install directory rather than asked of the browser.** On
/// Windows `chrome.exe --version` prints nothing anywhere a pipe can catch it —
/// it is a GUI subsystem binary, so it detaches and the shell gets an empty
/// stdout and a success. What Chrome does have is a directory named for the
/// version it is currently on, beside the executable, which the updater
/// maintains.
#[cfg(windows)]
fn windows_chrome_version() -> Result<String> {
    let mut tried = Vec::new();

    for root in chrome_roots() {
        tried.push(root.display().to_string());

        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };

        let mut best: Option<String> = None;

        for entry in entries.flatten() {
            let name = entry.file_name();

            let Some(name) = name.to_str() else {
                continue;
            };

            if !is_version(name) || !entry.path().is_dir() {
                continue;
            }

            if best.as_deref().is_none_or(|had| older(had, name)) {
                best = Some(name.to_owned());
            }
        }

        if let Some(version) = best {
            return Ok(version);
        }
    }

    bail!(
        "No Chrome found. Looked in: {}. The suite needs a browser to drive; \
         install Chrome, or install geckodriver and run with --browser firefox.",
        tried.join(", ")
    )
}

/// Everywhere Chrome installs itself on Windows, per-machine and per-user.
#[cfg(windows)]
fn chrome_roots() -> Vec<PathBuf> {
    const SUFFIX: &str = r"Google\Chrome\Application";

    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(SUFFIX))
        .collect()
}

/// Everywhere else, where the browser answers for itself.
#[cfg(not(windows))]
fn unix_chrome_version() -> Result<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let commands = chrome_commands(std::env::consts::OS, home.as_deref());

    for command in &commands {
        let Ok(output) = std::process::Command::new(command)
            .arg("--version")
            .output()
        else {
            continue;
        };

        if !output.status.success() {
            continue;
        }

        let line = String::from_utf8_lossy(&output.stdout);

        if let Some(version) = line.split_whitespace().find(|word| is_version(word)) {
            return Ok(version.to_owned());
        }
    }

    bail!(
        "No Chrome found: tried {}. The suite needs a browser to drive; install \
         Chrome, or install geckodriver and run with --browser firefox.",
        commands
            .iter()
            .map(|command| command.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// What Chrome may be started as, in the order it is looked for.
///
/// On macOS an installed Chrome is an application bundle and puts nothing on
/// `PATH`. The bundles come first there, since they are what chromedriver
/// starts.
#[cfg(not(windows))]
fn chrome_commands(os: &str, home: Option<&Path>) -> Vec<PathBuf> {
    const BUNDLE: &str = "Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

    const NAMES: [&str; 4] = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
    ];

    let bundles = [Some(Path::new("/")), home]
        .into_iter()
        .flatten()
        .filter(|_| os == "macos")
        .map(|root| root.join(BUNDLE));

    bundles.chain(NAMES.map(PathBuf::from)).collect()
}

/// Whether a word is a Chrome version: four numbers separated by dots.
fn is_version(word: &str) -> bool {
    let mut parts = 0;

    for part in word.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }

        parts += 1;
    }

    parts == 4
}

/// Whether `a` is an earlier version than `b`, compared number by number.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "used where Chrome will not say its own version")
)]
fn older(a: &str, b: &str) -> bool {
    let numbers = |v: &str| {
        v.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };

    numbers(a) < numbers(b)
}

/// The `MAJOR.MINOR.BUILD` a full version belongs to, which is how Chrome for
/// Testing keys what it publishes.
fn build_of(version: &str) -> Result<String> {
    let mut parts = version.split('.');

    let (Some(major), Some(minor), Some(build)) = (parts.next(), parts.next(), parts.next()) else {
        bail!("{version:?} is not a Chrome version");
    };

    Ok(format!("{major}.{minor}.{build}"))
}

/// Ask Chrome for Testing where the chromedriver for this build is.
fn download_url(
    downloads: &Downloads,
    index: &str,
    platform: &str,
    build: &str,
    installed: &str,
) -> Result<String> {
    let index: serde_json::Value = serde_json::from_slice(&downloads.get(index)?)
        .with_context(|| anyhow!("Reading {index}"))?;

    let entry = index
        .get("builds")
        .and_then(|builds| builds.get(build))
        .with_context(|| {
            anyhow!(
                "Chrome for Testing publishes nothing for build {build} (Chrome \
                 {installed} is installed). A Chrome newer than the index is the \
                 usual reason; a driver installed by hand and put on PATH is \
                 used in preference to anything fetched."
            )
        })?;

    let downloads = entry
        .get("downloads")
        .and_then(|downloads| downloads.get("chromedriver"))
        .and_then(serde_json::Value::as_array)
        .with_context(|| anyhow!("Build {build} publishes a Chrome but no chromedriver"))?;

    for download in downloads {
        if download.get("platform").and_then(serde_json::Value::as_str) == Some(platform) {
            let url = download
                .get("url")
                .and_then(serde_json::Value::as_str)
                .context("a download has a url")?;

            return Ok(url.to_owned());
        }
    }

    bail!("Build {build} publishes no chromedriver for {platform}")
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::time::Duration;

    use zip::write::SimpleFileOptions;

    use super::{
        Downloads, IDLE_TIMEOUT, build_of, cache_path, download, download_url, extract, is_version,
        older, platform, read_within,
    };
    use crate::driver::Engine;

    /// A zip laid out the way Chrome for Testing lays out its own.
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));

        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }

        zip.finish().unwrap().into_inner()
    }

    /// Everything in `dir`, by name.
    fn listing(dir: &Path) -> Vec<String> {
        let mut names = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    /// **The cache is keyed by build**, so a Chrome that updated itself looks
    /// somewhere new and fetches, and it lives under the build directory it is
    /// given, which is the one the run lock covers.
    #[test]
    fn a_fetched_driver_is_kept_per_build_under_the_build_directory() {
        let target = Path::new("/elsewhere/build");

        let at = cache_path(target, Engine::Chrome, "151.0.7922");
        let suffix = if cfg!(windows) { ".exe" } else { "" };

        assert_eq!(
            at,
            target
                .join("e2e")
                .join(format!("chromedriver-151.0.7922{suffix}"))
        );

        assert_ne!(at, cache_path(target, Engine::Chrome, "152.0.7977"));
    }

    /// Answer one request with the head of `body`, and with the rest of it a
    /// moment later: it has to be waited for, as over a network.
    fn serve(listener: &TcpListener, body: &[u8], rest: bool) -> TcpStream {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 1024];
        assert_ne!(stream.read(&mut request).unwrap(), 0);

        let (head, tail) = body.split_at(body.len() / 2);
        let length = body.len();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
        )
        .unwrap();
        stream.write_all(head).unwrap();
        std::thread::sleep(Duration::from_millis(50));

        if rest {
            stream.write_all(tail).unwrap();
        }

        stream
    }

    /// From the index to the driver in its place, called as the runner does:
    /// with no runtime around it.
    #[test]
    fn a_driver_is_fetched_by_way_of_the_index() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());

        let index = serde_json::json!({ "builds": { "151.0.7922": { "downloads": {
            "chromedriver": [
                { "platform": "win64", "url": "http://127.0.0.1:0/another" },
                { "platform": "linux64", "url": format!("{address}/archive") },
            ],
        } } } })
        .to_string();
        let zip = archive(&[("chromedriver-linux64/chromedriver", b"the driver")]);

        let server = std::thread::spawn(move || {
            serve(&listener, index.as_bytes(), true);
            serve(&listener, &zip, true);
        });

        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("e2e").join("chromedriver-151.0.7922");

        let downloads = Downloads::new(IDLE_TIMEOUT).unwrap();
        let url = download_url(
            &downloads,
            &format!("{address}/index"),
            "linux64",
            "151.0.7922",
            "151.0.7922.1",
        )
        .unwrap();
        download(&downloads, &url, "chromedriver", &at).unwrap();

        server.join().unwrap();
        assert_eq!(std::fs::read(&at).unwrap(), b"the driver");
    }

    /// A server that goes quiet part way ends the download, rather than the
    /// run waiting on it for ever.
    #[test]
    fn a_download_that_goes_quiet_is_given_up_on() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/driver", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || serve(&listener, b"the driver", false));

        let downloads = Downloads::new(Duration::from_millis(200)).unwrap();
        let error = format!("{:#}", downloads.get(&url).unwrap_err());

        // Open until here, so it is the quiet that ended it.
        drop(server.join().unwrap());
        assert!(error.starts_with(&format!("Reading {url}")), "{error}");
        assert!(error.contains("timed out"), "{error}");
    }

    /// The driver comes out of its subdirectory in the archive, executable,
    /// and nothing else is left beside it.
    #[test]
    fn extracting_puts_only_the_driver_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("e2e").join("chromedriver-151.0.7922");

        let zip = archive(&[
            ("chromedriver-linux64/LICENSE.chromedriver", b"license"),
            ("chromedriver-linux64/chromedriver", b"the driver"),
        ]);

        extract(&zip, "chromedriver", &at).unwrap();

        assert_eq!(std::fs::read(&at).unwrap(), b"the driver");
        assert_eq!(listing(at.parent().unwrap()), ["chromedriver-151.0.7922"]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&at).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        // A second fetch replaces the first rather than failing on it.
        let zip = archive(&[("chromedriver-linux64/chromedriver", b"a newer driver")]);
        extract(&zip, "chromedriver", &at).unwrap();

        assert_eq!(std::fs::read(&at).unwrap(), b"a newer driver");
        assert_eq!(listing(at.parent().unwrap()), ["chromedriver-151.0.7922"]);
    }

    /// An archive without the driver leaves nothing behind that a later run
    /// could take for one.
    #[test]
    fn an_archive_without_the_driver_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("chromedriver-151.0.7922");

        let zip = archive(&[("chromedriver-linux64/LICENSE.chromedriver", b"license")]);

        assert!(extract(&zip, "chromedriver", &at).is_err());
        assert!(listing(dir.path()).is_empty());
    }

    #[test]
    fn a_driver_over_the_limit_is_refused() {
        assert_eq!(read_within(&b"driver"[..], 6).unwrap(), b"driver");
        assert!(read_within(&b"driver"[..], 5).is_err());
    }

    /// Including Linux on ARM, which only recent builds are published for.
    #[test]
    fn platforms_are_named_as_chrome_for_testing_names_them() {
        assert_eq!(platform("linux", "x86_64"), Some("linux64"));
        assert_eq!(platform("linux", "aarch64"), Some("linux-arm64"));
        assert_eq!(platform("macos", "aarch64"), Some("mac-arm64"));
        assert_eq!(platform("windows", "x86"), Some("win32"));
        assert_eq!(platform("linux", "riscv64"), None);
    }

    /// **An ordinary install on macOS is an application bundle**, for every
    /// user or for one, and is on no `PATH`.
    #[cfg(not(windows))]
    #[test]
    fn chrome_is_looked_for_in_the_applications_of_a_mac() {
        use super::chrome_commands;

        let home = Path::new("/Users/somebody");
        let mac = chrome_commands("macos", Some(home));

        assert_eq!(
            mac[0],
            Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
        assert_eq!(
            mac[1],
            home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        );
        assert_eq!(mac[2], Path::new("google-chrome"));

        let linux = chrome_commands("linux", Some(home));
        assert_eq!(linux[0], Path::new("google-chrome"));
        assert_eq!(linux.len() + 2, mac.len());
    }

    /// **The shape test decides what gets turned into a download URL**, since it
    /// is what picks Chrome's version out of a directory listing that also holds
    /// files and `SetupMetrics`. Loose, it would name one of those.
    #[test]
    fn only_a_four_part_number_is_a_version() {
        assert!(is_version("151.0.7922.174"));
        assert!(is_version("99.0.0.0"));

        for not in [
            "151.0.7922",
            "151.0.7922.174.1",
            "SetupMetrics",
            "151.0.7922.x",
            "chrome.exe",
            "",
            "...",
            "151..7922.174",
        ] {
            assert!(!is_version(not), "{not:?} was taken for a version");
        }
    }

    /// **Numbers, not text.** Chrome's patch number runs past 99 within a build,
    /// so a lexicographic pick would leave a machine on `…99` while it is running
    /// `…138` — a major-version match by luck rather than by construction.
    #[test]
    fn the_newest_install_is_picked_by_number() {
        assert!(older("151.0.7922.99", "151.0.7922.138"));
        assert!(!older("151.0.7922.138", "151.0.7922.99"));

        assert!(older("151.0.7922.174", "152.0.7977.54"));
        assert!(!older("151.0.7922.174", "151.0.7922.174"));
    }

    /// The key Chrome for Testing publishes under is the build, which is the
    /// version with its patch taken off.
    #[test]
    fn a_version_names_the_build_it_belongs_to() {
        assert_eq!(build_of("151.0.7922.174").unwrap(), "151.0.7922");
        assert_eq!(build_of("113.0.5672.63").unwrap(), "113.0.5672");

        assert!(build_of("151.0").is_err());
    }
}

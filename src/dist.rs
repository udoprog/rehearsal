//! The frontend the suite serves, built by the suite rather than by hand.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use tokio::process::Command;

use crate::Frontend;

static DIST: OnceLock<PathBuf> = OnceLock::new();

/// Where this run's frontend is, once [`Frontend`] has been built. Always an
/// absolute path.
pub fn dist() -> Result<&'static Path> {
    let dist = DIST
        .get()
        .context("the frontend has not been built; see `Fixture::config`")?;

    Ok(dist.as_path())
}

/// Build the frontend, once, for the whole run.
pub(crate) async fn build(frontend: &Frontend, env: &[(OsString, OsString)]) -> Result<()> {
    if DIST.get().is_some() {
        return Ok(());
    }

    let Some((tool, dir)) = builder(frontend) else {
        return Ok(());
    };

    let dist = resolve(tool, dir, env).await?;
    let _ = DIST.set(dist);
    Ok(())
}

/// The tool that builds a frontend and the directory it runs in, if it has one
/// to build.
fn builder(frontend: &Frontend) -> Option<(&'static str, &Path)> {
    match frontend {
        Frontend::None => None,
        Frontend::Trunk(dir) => Some(("trunk", dir)),
        Frontend::Trug(dir) => Some(("trug", dir)),
    }
}

/// The build's own target directory, which is where everything the suite leaves
/// behind goes. Always an absolute path.
///
/// It is an absolute `CARGO_TARGET_DIR`, else the directory cargo built the
/// running test in, else a relative `CARGO_TARGET_DIR` taken from the current
/// directory, else `target` in the workspace root.
pub fn target_dir() -> Result<PathBuf> {
    // Kept, since on Linux the path of the running executable changes once
    // another build replaces it.
    static BUILT_IN: OnceLock<Option<PathBuf>> = OnceLock::new();

    let given = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|given| !given.is_empty())
        .map(PathBuf::from);

    let built_in = BUILT_IN.get_or_init(|| built_in(&std::env::current_exe().ok()?));

    choose_target(given, built_in.as_deref(), workspace_root)
}

fn choose_target(
    given: Option<PathBuf>,
    built_in: Option<&Path>,
    root: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    match (given, built_in) {
        (Some(given), _) if given.is_absolute() => Ok(given),
        (Some(given), None) => absolute(&given),
        (Some(_), Some(built_in)) => Ok(built_in.to_owned()),
        (None, None) => Ok(root()?.join("target")),
        (None, Some(built_in)) => {
            // The same directory by another path where `target` is a link.
            if let Ok(usual) = root().map(|root| root.join("target"))
                && same_directory(&usual, built_in)
            {
                return Ok(usual);
            }

            Ok(built_in.to_owned())
        }
    }
}

fn same_directory(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("making {} absolute", path.display()))
}

/// The target directory `exe` was built in, where cargo built it as a test and
/// it is still where cargo put it.
fn built_in(exe: &Path) -> Option<PathBuf> {
    let profile = profile_dir(exe)?;

    // A separate `build.build-dir` holds the executable but not this file.
    // Older versions of cargo, such as 1.95, write it there too, and that
    // directory is then taken for the target directory.
    if !profile.join(".cargo-lock").is_file() {
        return None;
    }

    // `--target` puts a directory between the two. Only the outermost one has
    // this file.
    profile
        .ancestors()
        .skip(1)
        .take(2)
        .find(|dir| dir.join(".rustc_info.json").is_file())
        .map(Path::to_owned)
}

/// The profile's directory for a test executable, which cargo names
/// `<name>-<hash>` and puts in `<profile>/deps`, or in newer versions, such as
/// 1.100, in `<profile>/build/<package>/<hash>/out`.
fn profile_dir(exe: &Path) -> Option<&Path> {
    let (_, hash) = exe.file_stem()?.to_str()?.rsplit_once('-')?;

    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    let dir = exe.parent()?;

    if dir.file_name()? == "deps" {
        return dir.parent();
    }

    let unit = dir.parent()?;
    let build = unit.parent()?.parent()?;

    let laid_out =
        dir.file_name()? == "out" && unit.file_name()? == hash && build.file_name()? == "build";

    if laid_out { build.parent() } else { None }
}

/// The workspace root: the nearest directory above the package under test
/// whose `Cargo.toml` declares a `[workspace]`, or the package itself where
/// none does.
///
/// Cargo says where the package is while it runs a test. A binary run outside
/// cargo has no such thing to go by, and the directory it was started in is
/// searched upwards instead.
pub fn workspace_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        let dir = PathBuf::from(dir);
        return Ok(search(&dir).unwrap_or(dir));
    }

    let from = std::env::current_dir().context("locating the current directory")?;

    search(&from).or_else(|| package(&from)).with_context(|| {
        format!(
            "locating the workspace root from {}: run under cargo, or from inside the workspace",
            from.display()
        )
    })
}

/// The nearest enclosing directory that is a workspace root, starting at
/// `from` and walking upwards.
fn search(from: &Path) -> Option<PathBuf> {
    from.ancestors()
        .find(|dir| is_root(dir))
        .map(Path::to_owned)
}

/// The nearest enclosing package, for a package that is its own workspace.
fn package(from: &Path) -> Option<PathBuf> {
    from.ancestors()
        .find(|dir| dir.join("Cargo.toml").is_file())
        .map(Path::to_owned)
}

/// Whether this directory's manifest declares a workspace.
fn is_root(dir: &Path) -> bool {
    let Ok(manifest) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
        return false;
    };

    manifest.lines().any(declares_workspace)
}

/// Whether a line of a manifest is the header of the `workspace` table or of
/// one inside it, any of which makes the package a workspace root.
fn declares_workspace(line: &str) -> bool {
    let Some(header) = line.trim_start().strip_prefix('[') else {
        return false;
    };

    let header = header.strip_prefix('[').unwrap_or(header).trim_start();

    let rest = ["workspace", "\"workspace\"", "'workspace'"]
        .into_iter()
        .find_map(|key| header.strip_prefix(key));

    rest.is_some_and(|rest| rest.trim_start().starts_with([']', '.']))
}

async fn resolve(tool: &str, dir: &Path, env: &[(OsString, OsString)]) -> Result<PathBuf> {
    if let Some(given) = std::env::var_os("E2E_DIST") {
        let given = PathBuf::from(given);

        if !given.join("index.html").is_file() {
            bail!(
                "E2E_DIST is set to {}, which holds no index.html",
                given.display()
            );
        }

        println!("serving the frontend from {}", given.display());
        return absolute(&given);
    }

    let root = workspace_root()?.join(dir);

    let dist = target_dir()?.join("e2e-dist");

    println!("building the frontend into {}", dist.display());

    let status = build_command(tool, &root, &dist, env)
        .status()
        .await
        .with_context(|| format!("running `{tool} build`, is {tool} installed?"))?;

    if !status.success() {
        bail!("`{tool} build` failed: {status}");
    }

    Ok(dist)
}

fn build_command(tool: &str, root: &Path, dist: &Path, env: &[(OsString, OsString)]) -> Command {
    let mut command = Command::new(tool);
    command
        .current_dir(root)
        .arg("build")
        .arg("--dist")
        .arg(dist);

    for (key, value) in env {
        command.env(key, value);
    }

    command
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{
        build_command, builder, built_in, choose_target, declares_workspace, is_root, package,
        profile_dir, search, target_dir,
    };
    use crate::{Config, Frontend};

    /// A tree shaped like a workspace: the manifest declaring it, and a
    /// package nested under it with a manifest of its own.
    fn workspace(at: &Path) {
        fs::write(
            at.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .expect("writing the manifest");
        fs::create_dir_all(at.join("crates/app/src")).expect("making the crates");
        fs::write(
            at.join("crates/app/Cargo.toml"),
            "[package]\nname = \"app\"\n",
        )
        .expect("writing a package manifest");
    }

    /// **The root is found from inside a package**, past the package's own
    /// manifest, which is the whole of what the search is for.
    #[test]
    fn the_root_is_found_from_somewhere_under_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let at = dir.path();

        workspace(at);

        assert_eq!(search(&at.join("crates/app/src")).as_deref(), Some(at));
        assert_eq!(search(&at.join("crates/app")).as_deref(), Some(at));

        let deep = at.join("crates/pod/macros/src");
        fs::create_dir_all(&deep).expect("making a nested crate");
        assert_eq!(search(&deep).as_deref(), Some(at));
    }

    /// The root is its own answer, since a walk begins where it is standing.
    #[test]
    fn the_root_is_found_from_the_root() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let at = dir.path();

        workspace(at);

        assert_eq!(search(at).as_deref(), Some(at));
    }

    /// **Nothing found is an answer rather than a panic**, because the caller
    /// has a sentence to say about it.
    #[test]
    fn somewhere_outside_a_workspace_finds_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let at = dir.path();

        fs::create_dir_all(at.join("elsewhere")).expect("making a directory");

        assert_eq!(search(&at.join("elsewhere")), None);
        assert_eq!(package(&at.join("elsewhere")), None);
    }

    /// **A package manifest is not a workspace**, since every package has
    /// one; but a package that is not in a workspace is its own root.
    #[test]
    fn a_lone_package_is_its_own_root() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let at = dir.path();

        fs::create_dir_all(at.join("src")).expect("making a directory");
        fs::write(at.join("Cargo.toml"), "[package]\nname = \"app\"\n")
            .expect("writing a manifest");

        assert!(!is_root(at));
        assert_eq!(search(&at.join("src")), None);
        assert_eq!(package(&at.join("src")).as_deref(), Some(at));
    }

    /// A `Cargo.toml` that is a *directory* is not a manifest.
    #[test]
    fn a_directory_called_cargo_toml_is_not_a_manifest() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let at = dir.path();

        fs::create_dir_all(at.join("Cargo.toml")).expect("making a directory");

        assert!(!is_root(at));
    }

    /// **Any table of the workspace makes a root**, however its header is
    /// written, and nothing that only looks like one does.
    #[test]
    fn a_workspace_is_told_by_its_table_headers() {
        for line in [
            "[workspace]",
            "[workspace] # every crate",
            "  [ workspace ]",
            "[workspace.package]",
            "[workspace . dependencies]",
            "[[workspace.metadata.app]]",
            "[\"workspace\"]",
        ] {
            assert!(declares_workspace(line), "{line:?} was missed");
        }

        for line in [
            "",
            "# [workspace]",
            "[package]",
            "[workspaces]",
            "[package.workspace]",
            "[workspace-hack]",
            "workspace = \"..\"",
        ] {
            assert!(!declares_workspace(line), "{line:?} was taken for one");
        }
    }

    /// Both places cargo puts a test executable name the profile's directory,
    /// and an executable anywhere else names nothing.
    #[test]
    fn a_test_executable_is_known_by_where_cargo_puts_it() {
        for exe in [
            "/w/target/debug/deps/api-5d4aace97df90d4a",
            "/w/target/debug/build/app/5d4aace97df90d4a/out/api-5d4aace97df90d4a",
        ] {
            assert_eq!(
                profile_dir(Path::new(exe)),
                Some(Path::new("/w/target/debug")),
                "{exe}"
            );
        }

        for exe in [
            "/usr/bin/api",
            "/w/target/debug/api",
            "/w/target/debug/examples/api-5d4aace97df90d4a",
            "/w/target/debug/deps/api",
            "/w/target/debug/build/app/0000000000000000/out/api-5d4aace97df90d4a",
            "/deps",
            "/",
        ] {
            assert_eq!(profile_dir(Path::new(exe)), None, "{exe}");
        }
    }

    /// **`--target` adds a directory, which is not the target directory**, and
    /// a separate build directory is not taken for one.
    #[test]
    fn the_target_directory_is_found_from_the_executable() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let target = dir.path().join("elsewhere");

        fs::create_dir_all(&target).expect("making the target directory");
        fs::write(target.join(".rustc_info.json"), "{}").expect("writing cargo's cache");

        for profile in ["debug", "x86_64-unknown-linux-gnu/release"] {
            let profile = target.join(profile);
            let exe = profile.join("deps/api-5d4aace97df90d4a");

            assert_eq!(built_in(&exe), None);

            fs::create_dir_all(&profile).expect("making the profile's directory");
            fs::write(profile.join(".cargo-lock"), "").expect("writing the lock");

            assert_eq!(built_in(&exe).as_deref(), Some(target.as_path()));
        }
    }

    /// **A relative directory is settled by where cargo built**, not by where
    /// the test or the frontend's build tool happens to run.
    #[test]
    fn a_relative_target_directory_is_made_absolute() {
        let root = std::env::current_dir().expect("the current directory");
        let built = root.join("built");
        let relative = || Some(PathBuf::from("out/target"));
        let workspace = || Ok(root.clone());

        assert_eq!(
            choose_target(relative(), Some(&built), workspace).unwrap(),
            built
        );
        assert_eq!(
            choose_target(relative(), None, workspace).unwrap(),
            root.join("out/target")
        );

        let absolute = root.join("given");
        assert_eq!(
            choose_target(Some(absolute.clone()), Some(&built), workspace).unwrap(),
            absolute
        );

        assert_eq!(choose_target(None, Some(&built), workspace).unwrap(), built);
        assert_eq!(
            choose_target(None, None, workspace).unwrap(),
            root.join("target")
        );

        assert!(target_dir().unwrap().is_absolute());
    }

    /// Trunk and trug are built the same way, by the tool of their own name
    /// in the directory given.
    #[test]
    fn each_frontend_names_its_tool() {
        let dir = PathBuf::from("web");

        assert_eq!(builder(&Frontend::None), None);
        assert_eq!(
            builder(&Frontend::Trunk(dir.clone())),
            Some(("trunk", dir.as_path()))
        );
        assert_eq!(
            builder(&Frontend::Trug(dir.clone())),
            Some(("trug", dir.as_path()))
        );
    }

    /// Configured frontend environment variables are passed to the build tool
    /// command without touching this process's own environment.
    #[test]
    fn frontend_env_is_applied_only_to_the_build_command() {
        let target = PathBuf::from("/tmp/e2e-wasm");
        let config = Config::default()
            .frontend_env("YEW_E2E_TEST_OPT", "2")
            .frontend_env("YEW_E2E_TEST_OPT", "s")
            .frontend_env("YEW_E2E_TEST_TARGET", &target);

        assert_eq!(std::env::var_os("YEW_E2E_TEST_OPT"), None);
        assert_eq!(std::env::var_os("YEW_E2E_TEST_TARGET"), None);

        let command = build_command(
            "trug",
            Path::new("/tmp/web"),
            Path::new("/tmp/dist"),
            &config.frontend_env,
        );
        let envs = command
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned)))
            .collect::<Vec<_>>();

        assert_eq!(
            envs,
            vec![
                (
                    OsString::from("YEW_E2E_TEST_OPT"),
                    Some(OsString::from("s"))
                ),
                (
                    OsString::from("YEW_E2E_TEST_TARGET"),
                    Some(OsString::from("/tmp/e2e-wasm"))
                ),
            ]
        );
    }

    #[test]
    fn empty_frontend_env_leaves_the_build_command_environment_alone() {
        let command = build_command("trunk", Path::new("/tmp/web"), Path::new("/tmp/dist"), &[]);
        assert_eq!(command.as_std().get_envs().count(), 0);
    }
}

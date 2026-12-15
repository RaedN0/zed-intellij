use std::fs;

use sha2::{Digest, Sha256};
use zed::serde_json;
use zed_extension_api::{self as zed, make_file_executable, Result};

use crate::language_servers::util;

pub struct IntelliJServer {
    cached_binary_path: Option<String>,
}

impl IntelliJServer {
    pub const LANGUAGE_SERVER_ID: &'static str = "intellij-server";

    // Server build 271.5315.0 of "Java and Kotlin by IntelliJ IDEA"
    // (VS Code marketplace id: JetBrains.intellij-server, wrapper 1.0.238,
    // published 2026-12-15; product version 2027.1 — a full platform branch on
    // from 1.0's 2026.3).
    //
    // NOTE (no more source-roots patch): 1.0 (263.7084.0) needed a local rebuild
    // of plugins/kotlin.lsp/lib/workspace-import-maven-plugin.jar because
    // `kotlinSourceDirs` only read `<sourceDir>` children and dropped the
    // OpenAPI generated-source roots. 271.2085.0 fixes this upstream:
    // `kotlinSourceDirs(plugin, basedir, test)` resolves `<sourceDirs>` children
    // against the module basedir, and `SourceRootData.generated` is now a
    // serialized field populated by `markRootsUnderBuildDirectoryGenerated`.
    // Do NOT re-apply the old patched jar — it is built against the 263-era
    // sources and would revert exactly that.
    //
    // NOTE (layout): the archive's top-level directory is the PRODUCT version
    // (`intellij-server-2027.1`) since 1.0 — `locate_server_binary` scans for it
    // instead of hardcoding the name, and `bundled_java_home` walks into it.
    //
    // NOTE (launcher): 271 ships `bin/lsp-router` + `bin/restarter` and routes a
    // stdio LSP client to a per-workspace server that outlives the editor
    // session (`--socket`, `--multi-client`, `--idle-timeout`, state under
    // $INTELLIJ_LSP_PORT_DIR). `bin/intellij-server` stays the entry point and
    // still accepts `--stdio` / `--eula`, so the proxy keeps its place on the
    // pipe — but diagnostics cached by the proxy may predate a server restart.
    //
    // NOTE (271.3588.0, from 271.2085.0): patch-level bump inside the same
    // 2027.1 platform branch — verified against the wrapper 1.0.162 bundle:
    // `bin/intellij-server`, `bin/lsp-router` and `bin/restarter` are still the
    // entry points, `product-info.json` is unchanged in the parts this
    // extension depends on (mainClass, `--stdio`), the distribution still ships
    // its own `jbr/` (Java 25, per `minRequiredJavaVersion`), and EULA.txt is
    // byte-identical — so `EULA_SHA256_16` does not move.
    //
    // NOTE (271.5315.0, from 271.3588.0): patch-level bump inside the same
    // 2027.1 platform branch, verified against the wrapper 1.0.238 bundle:
    // same flat archive layout, `bin/intellij-server`, `bin/lsp-router` and
    // `bin/restarter` are still the entry points (a new `bin/warmup.py` sits
    // beside them), `product-info.json` still reports 2027.1 with the same
    // launcher, and the bundled `jbr/` (Java 25) is unchanged. EULA.txt DID
    // change this time, so `EULA_SHA256_16` moved. Content delta: the server
    // now bundles `bazel.java` / `bazel.java.lsp` (Bazel project import, a
    // third build system alongside Gradle/Maven, selected via `intellij.projects`
    // `{"type": "bazel", "path": …}` + optional `project-path`), the `junit`
    // plugin was folded into `testing-jvm`, the Kotlin plugin was repackaged
    // (`plugins/kotlin/lib/` → `plugins/kotlin/lib/modules/`, kotlinc analysis
    // API split), and `kotlin.lsp` grew its own gradle/maven import jars.
    //
    // License: the server needs an IDEA Ultimate license after the 30-day trial
    // (launcher enforces it like the EULA).
    pub const SERVER_VERSION: &'static str = "271.5315.0";
    // First 16 hex chars of sha256(EULA.txt) of build 271.5315.0. The launcher
    // enforces the EULA before the LSP handshake; passing the hash via
    // `--eula=<hash>` records acceptance for this user+machine. Unchanged from
    // 263.7084.0 through 271.3588.0, but build 271.5315.0 ships a new
    // EULA.txt (verified against the wrapper 1.0.238 bundle).
    //
    // FALLBACK ONLY — [`eula_hash`](Self::eula_hash) prefers the hash computed
    // from the EULA.txt of whatever distribution is actually installed, so a
    // version bump cannot leave this value stale.
    pub const EULA_SHA256_16: &'static str = "34d850193ee04897";

    pub fn new() -> Self {
        IntelliJServer {
            cached_binary_path: None,
        }
    }

    /// The JDK the distribution ships (`jbr/`), for machines that have no
    /// `JAVA_HOME` of their own. Returns `None` until the distro is extracted or
    /// when the build has no bundled runtime.
    ///
    /// The path is relative to the extension's work directory, like
    /// [`language_server_binary_path`](Self::language_server_binary_path) — the
    /// sandbox can only stat paths inside it.
    pub fn bundled_java_home(&self) -> Option<String> {
        let extension_dir = format!("{}-{}", Self::LANGUAGE_SERVER_ID, Self::SERVER_VERSION);
        let distro = locate_server_home(&extension_dir, exe_suffix())?;
        // macOS keeps the JDK under Contents/Home, Linux/Windows use jbr itself.
        let candidates = [
            format!("{distro}/jbr/Contents/Home"),
            format!("{distro}/jbr"),
        ];
        candidates.into_iter().find(|home| {
            let java = format!("{home}/bin/java{}", exe_suffix());
            fs::metadata(&java).is_ok_and(|metadata| metadata.is_file())
        })
    }

    /// The EULA acceptance hash to pass as `--eula=<hash>`.
    ///
    /// The launcher compares this against `sha256(EULA.txt)[:16]` of its own
    /// bundle before it starts, so it has to track the *installed* version
    /// rather than a value pinned in this source file — see
    /// [`EULA_SHA256_16`](Self::EULA_SHA256_16), which is only the last resort.
    ///
    /// Resolution order:
    /// 1. `lsp.intellij-server.settings.eula_hash` — explicit override,
    /// 2. the `EULA.txt` shipped inside the installed distribution
    ///    (`<server home>/EULA.txt`),
    /// 3. [`EULA_SHA256_16`](Self::EULA_SHA256_16) — the hash of the pinned
    ///    build, for the window in which no distribution is extracted yet.
    pub fn eula_hash(&self, configuration: &Option<serde_json::Value>) -> String {
        if let Some(hash) = eula_hash_override(configuration) {
            return hash.to_string();
        }

        match self.eula_txt_path().and_then(|path| fs::read(path).ok()) {
            Some(data) => sha256_prefix_16(&data),
            None => Self::EULA_SHA256_16.to_string(),
        }
    }

    /// Locate the `EULA.txt` of the installed distribution — `<server
    /// home>/EULA.txt`, one level above the `bin/` directory that holds
    /// `intellij-server`.
    ///
    /// Prefers the directory of the already-resolved binary, and falls back to
    /// scanning the pinned version's extension directory so the hash is still
    /// available on the very first launch.
    fn eula_txt_path(&self) -> Option<String> {
        let from_binary = self
            .cached_binary_path
            .as_deref()
            .map(std::path::Path::new)
            .and_then(|binary| binary.parent())
            .and_then(|bin_dir| bin_dir.parent())
            .map(|home| home.join("EULA.txt"));
        if let Some(path) = from_binary.filter(|path| path.is_file()) {
            return Some(path.to_string_lossy().into_owned());
        }

        let extension_dir = format!("{}-{}", Self::LANGUAGE_SERVER_ID, Self::SERVER_VERSION);
        let home = locate_server_home(&extension_dir, exe_suffix())?;
        let path = std::path::Path::new(&home).join("EULA.txt");
        path.is_file().then(|| path.to_string_lossy().into_owned())
    }

    pub fn language_server_binary_path(
        &mut self,
        language_server_id: &zed::LanguageServerId,
    ) -> Result<String> {
        if let Some(path) = self.cached_binary_path.as_ref() {
            return Ok(path.clone());
        }

        zed::set_language_server_installation_status(
            language_server_id,
            &zed::LanguageServerInstallationStatus::CheckingForUpdate,
        );

        let version = Self::SERVER_VERSION.to_string();

        zed::set_language_server_installation_status(
            language_server_id,
            &zed::LanguageServerInstallationStatus::Downloading,
        );

        let binary_path = download_from_jetbrains(version)?;

        self.cached_binary_path = Some(binary_path.clone());
        Ok(binary_path)
    }
}

fn download_from_jetbrains(version: String) -> Result<String> {
    let (os, arch) = zed_extension_api::current_platform();

    // macOS arm: intellij-server-<v>-aarch64.sit, x64: intellij-server-<v>.sit
    // Linux x64: .tar.gz, arm: -aarch64.tar.gz; Windows: .win.zip / -aarch64.win.zip
    let arch_suffix = match arch {
        zed::Architecture::X8664 => "",
        zed::Architecture::Aarch64 => "-aarch64",
        _ => return Err("Platform X86 is not supported by the IntelliJ server.".to_owned()),
    };

    let asset_name = match os {
        zed::Os::Windows => format!("intellij-server-{version}{arch_suffix}.win.zip"),
        zed::Os::Mac => format!("intellij-server-{version}{arch_suffix}.sit"),
        zed::Os::Linux => format!("intellij-server-{version}{arch_suffix}.tar.gz"),
    };

    // NOTE: unlike kotlin-server, this product is served from
    // download.jetbrains.com (language-server/intellij-server/), not from the
    // kotlin-lsp RELEASES CDN path.
    let url = format!(
        "https://download.jetbrains.com/language-server/intellij-server/{version}/{asset_name}"
    );

    let extension_dir = format!(
        "{server_id}-{version}",
        server_id = IntelliJServer::LANGUAGE_SERVER_ID
    );

    if !fs::metadata(&extension_dir).is_ok_and(|metadata| metadata.is_dir()) {
        let downloaded_file_type = match os {
            // `sit` == zip, per the kotlin-server packaging
            zed::Os::Windows | zed::Os::Mac => zed_extension_api::DownloadedFileType::Zip,
            zed::Os::Linux => zed_extension_api::DownloadedFileType::GzipTar,
        };
        zed::download_file(&url, &extension_dir, downloaded_file_type)?;
        util::remove_outdated_versions(IntelliJServer::LANGUAGE_SERVER_ID, &extension_dir)?;
    }

    let binary_path = locate_server_binary(&extension_dir, exe_suffix())?;

    if !fs::metadata(&binary_path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!(
            "IntelliJ server download succeeded but binary is missing at {binary_path}"
        ));
    }
    make_file_executable(&binary_path)?;

    Ok(binary_path)
}

/// Find the extracted distribution root inside `extension_dir` — the directory
/// holding `bin/intellij-server<suffix>`.
///
/// The archive's top-level directory name is NOT stable across builds: through
/// the 263.6379.0 RC it was the build number (`intellij-server-263.6379.0`),
/// from 1.0 on it is the product version (`intellij-server-2026.3`, then
/// `intellij-server-2027.1`), and the Windows zip may extract flat. So scan one
/// level deep instead of hardcoding the inner directory name.
fn locate_server_home(extension_dir: &str, exe_suffix: &str) -> Option<String> {
    let binary_name = format!("intellij-server{exe_suffix}");

    let entries = fs::read_dir(extension_dir).ok()?;
    for entry in entries.flatten() {
        if entry.path().join("bin").join(&binary_name).is_file() {
            return Some(entry.path().to_string_lossy().into_owned());
        }
    }

    // Flat extraction fallback (no top-level directory).
    let flat = format!("{extension_dir}/bin/{binary_name}");
    if fs::metadata(&flat).is_ok_and(|metadata| metadata.is_file()) {
        return Some(extension_dir.to_owned());
    }
    None
}

/// Find `bin/intellij-server<suffix>` inside the extracted distribution.
fn locate_server_binary(extension_dir: &str, exe_suffix: &str) -> Result<String> {
    let binary_name = format!("intellij-server{exe_suffix}");
    locate_server_home(extension_dir, exe_suffix)
        .map(|home| format!("{home}/bin/{binary_name}"))
        .ok_or_else(|| {
            format!(
                "intellij-server binary not found under {extension_dir} \
                 (expected <top-level>/bin/{binary_name})"
            )
        })
}

/// The executable suffix for the current platform (`""` outside Windows).
fn exe_suffix() -> &'static str {
    match zed_extension_api::current_platform().0 {
        zed::Os::Windows => ".exe",
        _ => "",
    }
}

/// `lsp.intellij-server.settings.eula_hash`, if the user set a non-empty one.
///
/// Kept separate from [`IntelliJServer::eula_hash`] so the precedence rule can
/// be tested without touching the WASI filesystem APIs.
fn eula_hash_override(configuration: &Option<serde_json::Value>) -> Option<&str> {
    configuration
        .as_ref()
        .and_then(|settings| settings.pointer("/eula_hash"))
        .and_then(|value| value.as_str())
        .filter(|hash| !hash.is_empty())
}

/// First 16 hex chars (64 bits) of the SHA-256 digest of `data` — the form the
/// launcher expects for `--eula=<hash>`.
fn sha256_prefix_16(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    format!("{:016x}", u64::from_be_bytes(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_prefix_matches_known_digest() {
        // sha256("") = e3b0c44298fc1c149afbf4c8996fb924...
        assert_eq!(sha256_prefix_16(b""), "e3b0c44298fc1c14");
    }

    #[test]
    fn sha256_prefix_is_sixteen_hex_chars() {
        let prefix = sha256_prefix_16(b"JetBrains User Agreement");
        assert_eq!(prefix.len(), 16);
        assert!(prefix.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn eula_hash_prefers_settings_override() {
        let server = IntelliJServer::new();
        let settings = Some(serde_json::json!({ "eula_hash": "0123456789abcdef" }));
        assert_eq!(server.eula_hash(&settings), "0123456789abcdef");
    }

    #[test]
    fn eula_hash_override_ignores_empty_and_missing_values() {
        assert_eq!(eula_hash_override(&None), None);
        assert_eq!(eula_hash_override(&Some(serde_json::json!({}))), None);
        assert_eq!(
            eula_hash_override(&Some(serde_json::json!({ "eula_hash": "" }))),
            None
        );
        let settings = Some(serde_json::json!({ "eula_hash": "0123456789abcdef" }));
        assert_eq!(eula_hash_override(&settings), Some("0123456789abcdef"));
    }

    #[test]
    fn pinned_fallback_is_a_well_formed_eula_hash() {
        // The launcher compares 16 hex chars, so a truncated/typo'd constant
        // would fail the handshake instead of falling back gracefully.
        assert_eq!(IntelliJServer::EULA_SHA256_16.len(), 16);
        assert!(IntelliJServer::EULA_SHA256_16
            .chars()
            .all(|c| c.is_ascii_hexdigit()));
    }
}

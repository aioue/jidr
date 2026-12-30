//! An in-process daemon with the root provider: the fake backend, a fake
//! Studio SDK and a fake `adb` whose adbd remembers `root` / `unroot` and which
//! simulates Magisk (`su`, the `magisk` binary and the su-policy database).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jidr_backend::fake::FakeBackend;
use jidr_core::provider::{CallCtx, CommandProvider, DaemonContext};
use jidr_core::{Device, ImageRef, JidrPaths, JidrResult};
use jidr_daemon::{Daemon, DaemonConfig};
use jidr_testkit::{Call, Reply, install_fake_fn};
use serde_json::{Value, json};

/// The Magisk version the fake APK (and fake `magisk -v`) reports.
pub const MAGISK_VERSION: &str = "30.7";

/// adb as the fake device answers it. adbd's uid lives in `adbd-uid` next
/// to the fake, so it survives "reboots" unless a test resets it (a real
/// reboot starts adbd as shell again); `su-granted` records whether the
/// shell's su request has been granted. The other files next to it record
/// what was asked, or switch a behaviour on.
fn fake_adb(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    let state = dir.join("adbd-uid");
    if !state.is_file() {
        put(&state, "2000\n");
    }
    match call.arg(0) {
        "root" => {
            put(&state, "0\n");
            reply.out("restarting adbd as root\n");
        }
        "unroot" => {
            put(&state, "2000\n");
            reply.out("restarting adbd as non root\n");
        }
        "devices" => reply.out(
            "List of devices attached\nemulator-5556\tdevice\nemulator-5558\tdevice\nemulator-5560\tdevice\n",
        ),
        "push" => {
            // Keep what was pushed: the CA certificate scripts read it back.
            let pushed = dir.join("pushed");
            let _ = std::fs::remove_dir_all(&pushed);
            let _ = std::fs::remove_file(&pushed);
            copy_all(Path::new(call.arg(1)), &pushed);
            append(&dir.join("push-dests"), call.arg(2));
            reply.out("pushed\n");
        }
        // Writable /system (#25): the first remount turns verity off and asks
        // for a reboot; after it, remount makes /system writable through an
        // overlay.
        "remount" => {
            if dir.join("verity-off").exists() {
                put(&dir.join("system-rw"), "");
                put(&dir.join("overlay"), "");
                reply.out("remount succeeded\n");
            } else if dir.join("remount-says-done").exists() {
                // As on API 30: the first remount sets the overlay up and
                // reports success, but /system stays read-only until the
                // guest reboots.
                put(&dir.join("verity-off"), "");
                put(&dir.join("overlay"), "");
                reply.out("Using overlayfs for /system\nremount succeeded\n");
            } else {
                put(&dir.join("verity-off"), "");
                reply.out("Successfully disabled verification\n");
                reply.out("Now reboot your device for settings to take effect\n");
            }
        }
        "enable-verity" => {
            for f in ["verity-off", "system-rw", "overlay"] {
                let _ = std::fs::remove_file(dir.join(f));
            }
            append(&dir.join("verity-enabled"), "1");
            reply.out("Successfully enabled verity\n");
        }
        "reboot" => {
            // A guest reboot: adbd comes back as shell, /system is read-only again.
            put(&state, "2000\n");
            let _ = std::fs::remove_file(dir.join("system-rw"));
            append(&dir.join("reboots"), "1");
        }
        "install" | "uninstall" => reply.out("Success\n"),
        "logcat" => reply.out("I/fake: hello\n"),
        "shell" => return shell(dir, call.arg(1), reply),
        _ => reply.out("ok\n"),
    }
    0
}

/// `adb shell <cmd>` on the fake device.
fn shell(dir: &Path, cmd: &str, reply: &mut Reply) -> i32 {
    let has = |f: &str| dir.join(f).exists();
    let uid = std::fs::read_to_string(dir.join("adbd-uid")).unwrap_or_default();
    let uid = uid.trim();
    let name = if uid == "0" { "root" } else { "shell" };
    let granted = has("su-granted");
    let sqlite = [
        "/debug_ramdisk/magisk --sqlite",
        "/sbin/magisk --sqlite",
        "/data/adb/magisk/magisk --sqlite",
    ];
    let mut fail = |msg: &str| {
        reply.err(msg);
        1
    };
    if cmd == "id -u" {
        reply.out(format!("{uid}\n"));
    } else if cmd.starts_with("id") {
        reply.out(format!(
            "uid={uid}({name}) gid={uid}({name}) groups={uid}({name})\n"
        ));
    } else if cmd == "su -c id" {
        // `su-stuck`: su doesn't answer (2026-11-03) until the grant is
        // written again, after the recovery cold boot.
        if has("su-stuck") {
            return fail("su: no answer\n");
        }
        if !granted {
            return fail("su: Permission denied\n");
        }
        reply.out("uid=0(root) gid=0(root) groups=0(root)\n");
    } else if cmd == "su -c 'magisk -v'" || cmd == "su -c magisk -v" {
        if !granted {
            return fail("su: Permission denied\n");
        }
        reply.out("30.7:MAGISK:R\n");
    } else if cmd == "[ -x /debug_ramdisk/magisk ] && echo yes"
        || cmd == "[ -x /sbin/magisk ] && echo yes"
    {
        reply.out("yes\n");
    } else if sqlite.iter().any(|p| cmd.starts_with(p)) {
        if cmd.contains("REPLACE INTO policies") {
            if granted {
                let _ = std::fs::remove_file(dir.join("su-stuck"));
            }
            put(&dir.join("su-granted"), "1\n");
            append(&dir.join("grant-writes"), "1");
            reply.out("done\n");
        } else if cmd.contains("SELECT policy FROM policies") {
            reply.out(if granted { "policy=2\n" } else { "policy=0\n" });
        } else {
            reply.out("done\n");
        }
    } else if cmd
        == "cat /data/user_de/0/com.topjohnwu.magisk/shared_prefs/com.topjohnwu.magisk_preferences.xml"
    {
        let Ok(v) = std::fs::read_to_string(dir.join("auto-response")) else {
            return 1;
        };
        reply.out(format!(
            "<map><string name=\"su_auto_response\">{}</string></map>\n",
            v.trim()
        ));
    } else if cmd == "su -c 'sh /data/local/tmp/jidr-cacerts/apply.sh'" {
        // root.cacert.*: apply.sh copies certificates into (or deletes them
        // from) Jidr's module; the fake module is `cacerts/` and the store
        // always has what the module has.
        apply_cacerts(dir);
        append(&dir.join("cacert-applied"), "1");
    } else if cmd == "su -c 'sh /data/local/tmp/jidr-cacerts/state.sh'" {
        reply.out("store /apex/com.android.conscrypt/cacerts\n");
        let mut certs: Vec<PathBuf> = std::fs::read_dir(dir.join("cacerts"))
            .map(|d| d.filter_map(|e| Some(e.ok()?.path())).collect())
            .unwrap_or_default();
        certs.sort();
        for cert in certs.iter().filter(|c| c.is_file()) {
            let name = cert.file_name().unwrap().to_string_lossy();
            reply.out(format!("cert {name} 1\n"));
            reply.out(std::fs::read(cert).unwrap_or_default());
        }
    } else if cmd == "su -c 'sh /data/local/tmp/jidr-cacerts/check.sh'" {
        reply.out("absent\n");
    } else if cmd.starts_with("touch /system/.jidr-rw") {
        if !(has("system-rw") && uid == "0") {
            return fail("touch: '/system/.jidr-rw': Read-only file system\n");
        }
        reply.out("writable\n");
    } else if cmd.starts_with("grep -qE '^overlay") {
        if !has("overlay") {
            return 1;
        }
        reply.out("overlay\n");
    } else if cmd.starts_with("[ -e /dev/.jidr-reboot-pending ]") {
        reply.out("1\n");
    } else if cmd.starts_with("su -c 'magisk --install-module ") {
        // Module installs (D35, ADR-0004): `magisk --install-module` stages
        // the module; after it, Magisk reports it loaded. `zygisk-off`
        // stores 0.
        append(&dir.join("module-installs"), "1");
        reply.out("- Done\n");
    } else if cmd.starts_with("su -c 'test -f /data/adb/modules/") {
        if has("module-installs") {
            reply.out("loaded\n");
        }
    } else if cmd.contains("SELECT value FROM settings WHERE key='zygisk'") {
        if has("zygisk-off") {
            reply.out("value=0\n");
        }
    } else if cmd == "am force-stop com.topjohnwu.magisk" {
        append(&dir.join("force-stopped"), "1");
        reply.out("ok\n");
    } else if cmd == "svc power shutdown" {
        append(&dir.join("shutdowns"), "1");
    } else if cmd.contains("su_auto_response") {
        // root.auto_grant writes Magisk's SharedPreferences; remember the value.
        let v = if cmd.contains("\">2</string>") {
            "2"
        } else {
            "0"
        };
        put(&dir.join("auto-response"), &format!("{v}\n"));
        reply.out(format!(
            "<map><string name=\"su_auto_response\">{v}</string></map>\n"
        ));
    } else {
        reply.out("ok\n");
    }
    0
}

/// Acts out the pushed `apply.sh`: its `cp /data/local/tmp/jidr-cacerts/<hash>.<n> …`
/// lines copy into `cacerts/`, its `rm -f …/<name>` lines delete from it.
fn apply_cacerts(dir: &Path) {
    let (pushed, certs) = (dir.join("pushed"), dir.join("cacerts"));
    std::fs::create_dir_all(&certs).unwrap();
    let script = std::fs::read_to_string(pushed.join("apply.sh")).unwrap_or_default();
    for line in script.lines() {
        if let Some((name, _)) = line
            .strip_prefix("cp /data/local/tmp/jidr-cacerts/")
            .and_then(|rest| rest.split_once(' '))
            && name.split_once('.').is_some_and(|(hash, n)| {
                hash.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    && n.chars().all(|c| c.is_ascii_digit())
            })
        {
            let _ = std::fs::copy(pushed.join(name), certs.join(name));
        }
        if let Some(path) = line.strip_prefix("rm -f ") {
            let name = path.trim().rsplit('/').next().unwrap_or_default();
            let _ = std::fs::remove_file(certs.join(name));
        }
    }
}

fn put(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn append(path: &Path, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

/// `cp -R src dst` into a `dst` that doesn't exist yet.
fn copy_all(src: &Path, dst: &Path) {
    if src.is_dir() {
        std::fs::create_dir_all(dst).unwrap();
        for e in std::fs::read_dir(src).unwrap() {
            let e = e.unwrap();
            copy_all(&e.path(), &dst.join(e.file_name()));
        }
    } else {
        let _ = std::fs::copy(src, dst);
    }
}

pub struct Env {
    pub tmp: tempfile::TempDir,
    pub studio: PathBuf,
    pub apk: PathBuf,
    pub backend: Arc<FakeBackend>,
    pub daemon: Arc<Daemon>,
    pub ctx: CallCtx,
}

/// A minimal, parseable pristine ramdisk (one uncompressed cpio segment).
fn valid_ramdisk() -> Vec<u8> {
    let mut a = jidr_cpio::Archive::new();
    a.insert(jidr_cpio::Entry::file(
        "init",
        0o750,
        b"#!stock init".to_vec(),
    ));
    let ramdisk = jidr_cpio::Ramdisk {
        segments: vec![jidr_cpio::Segment {
            compression: jidr_cpio::Compression::None,
            archive: a,
        }],
        trailing: Vec::new(),
    };
    ramdisk.to_bytes().unwrap()
}

/// Writes a valid pristine ramdisk over the fake SDK's `ramdisk.img` (the fake
/// SDK writes a single byte, which the cpio parser can't read).
fn write_valid_ramdisks(studio: &Path) {
    let base = jidr_daemon::testing::fake_image();
    for tag in ["google_apis", "google_apis_playstore"] {
        let image = ImageRef {
            tag: tag.to_string(),
            ..base.clone()
        };
        let path = studio.join(image.sysdir()).join("ramdisk.img");
        std::fs::write(path, valid_ramdisk()).unwrap();
    }
}

/// A synthetic Magisk release APK: a zip with the payload libraries, the
/// environment files and `assets/util_functions.sh` declaring the version.
fn write_fake_apk(dir: &Path, version: &str) -> PathBuf {
    let path = dir.join(format!("Magisk-v{version}.apk"));
    let file = std::fs::File::create(&path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    let add = |zip: &mut zip::ZipWriter<std::fs::File>, name: &str, body: &[u8]| {
        zip.start_file(name, opts).unwrap();
        use std::io::Write;
        zip.write_all(body).unwrap();
    };
    for abi in ["arm64-v8a", "x86_64"] {
        add(
            &mut zip,
            &format!("lib/{abi}/libmagiskinit.so"),
            b"magiskinit",
        );
        add(&mut zip, &format!("lib/{abi}/libmagisk.so"), b"magisk");
        add(&mut zip, &format!("lib/{abi}/libinit-ld.so"), b"init-ld");
        add(
            &mut zip,
            &format!("lib/{abi}/libmagiskpolicy.so"),
            b"magiskpolicy",
        );
    }
    add(&mut zip, "assets/stub.apk", b"stub");
    add(
        &mut zip,
        "assets/util_functions.sh",
        format!("MAGISK_VER='{version}'\nMAGISK_VER_CODE=30700\n").as_bytes(),
    );
    add(&mut zip, "assets/boot_patch.sh", b"#!/system/bin/sh\n");
    add(&mut zip, "assets/addon.d.sh", b"#!/system/bin/sh\n");
    add(&mut zip, "assets/chromeos/futility", b"futility");
    add(&mut zip, "assets/chromeos/kernel_data_key.vbprivk", b"key");
    add(&mut zip, "assets/chromeos/kernel.keyblock", b"keyblock");
    zip.finish().unwrap();
    path
}

impl Env {
    pub async fn start() -> Self {
        Self::start_with(jidr_root::provider()).await
    }

    /// An `Env` whose daemon registers `root` as its root provider.
    pub async fn start_with(root: Arc<dyn CommandProvider>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let studio = jidr_daemon::testing::fake_studio(&tmp.path().join("studio")).unwrap();
        let tools = studio.join("platform-tools");
        let dir = tools.clone();
        install_fake_fn(&tools, "adb", move |call, reply| {
            fake_adb(&dir, call, reply)
        })
        .unwrap();
        write_valid_ramdisks(&studio);
        let apk = write_fake_apk(tmp.path(), MAGISK_VERSION);
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("repository2-3.xml"),
            "<sdk:sdk-repository xmlns:sdk=\"x\"/>",
        )
        .unwrap();
        let backend = Arc::new(FakeBackend::new());
        let daemon = Daemon::builder(
            DaemonConfig {
                paths: JidrPaths::under(tmp.path().join("j")),
                studio_sdk: Some(studio.clone()),
                idle_timeout: None,
                sdk_repo: Some(format!("file://{}/", repo.display())),
            },
            backend.clone(),
        )
        // As in `TestDaemon`: a 1 TB host, so the RAM budget (D42) never
        // depends on the machine running the tests.
        .host_memory(jidr_sdk::host::HostMemory {
            total_mb: 1 << 20,
            available_mb: 1 << 19,
        })
        .provider(root)
        .build()
        .unwrap();
        let ctx = CallCtx::new(daemon.state().clone());
        Self {
            tmp,
            studio,
            apk,
            backend,
            daemon,
            ctx,
        }
    }

    pub async fn call(&self, method: &str, params: Value) -> JidrResult<Value> {
        let (provider, _) = self.daemon.registry().get(method).unwrap();
        provider.call(&self.ctx, method, params).await
    }

    pub async fn create(&self, name: &str, image: &str, root_mode: Option<&str>) -> Device {
        let mut params = json!({ "name": name, "image": image });
        if let Some(mode) = root_mode {
            params["root_mode"] = json!(mode);
        }
        self.call("device.create", params).await.unwrap();
        self.device(name).await
    }

    /// Another fake release APK.
    pub fn apk_of(&self, version: &str) -> PathBuf {
        write_fake_apk(self.tmp.path(), version)
    }

    pub async fn device(&self, name: &str) -> Device {
        self.daemon.state().device(name).await.unwrap()
    }

    pub fn adbd_uid(&self) -> String {
        std::fs::read_to_string(self.studio.join("platform-tools/adbd-uid"))
            .unwrap_or_else(|_| "2000".into())
            .trim()
            .to_string()
    }

    /// A file the fake adb writes next to itself (`platform-tools/<name>`).
    pub fn adb_file(&self, name: &str) -> PathBuf {
        self.studio.join("platform-tools").join(name)
    }

    /// How many lines the fake adb appended to `platform-tools/<name>`.
    pub fn adb_count(&self, name: &str) -> usize {
        std::fs::read_to_string(self.adb_file(name))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    /// What a real reboot does to adbd.
    pub fn reset_adbd(&self, uid: &str) {
        std::fs::write(
            self.studio.join("platform-tools/adbd-uid"),
            format!("{uid}\n"),
        )
        .unwrap();
    }

    /// Whether the fake Magisk has granted the shell su.
    pub fn su_granted(&self) -> bool {
        self.studio.join("platform-tools/su-granted").exists()
    }

    /// Makes the shell `su` hang after the grant, as on 2026-11-03, until
    /// the grant is written a second time.
    pub fn stick_su(&self) {
        std::fs::write(self.studio.join("platform-tools/su-stuck"), b"1").unwrap();
    }

    pub fn revoke_su(&self) {
        let _ = std::fs::remove_file(self.studio.join("platform-tools/su-granted"));
    }

    /// The Magisk automatic-response value the fake adb last wrote ("" if never).
    pub fn auto_response(&self) -> String {
        std::fs::read_to_string(self.studio.join("platform-tools/auto-response"))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    /// The CA certificate files in the fake device's Jidr module.
    pub fn cacert_files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.studio.join("platform-tools/cacerts"))
            .map(|d| {
                d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// SHA-256 of the pristine `ramdisk.img` the fake SDK provides.
    pub fn pristine_sha256(&self) -> String {
        let image = jidr_daemon::testing::fake_image();
        jidr_sdk::cache::sha256_file(&self.studio.join(image.sysdir()).join("ramdisk.img")).unwrap()
    }

    /// The per-device patched ramdisk path for the pinned version.
    pub fn patched_ramdisk(&self, device: &Device) -> PathBuf {
        self.daemon
            .state()
            .paths()
            .avd_home()
            .join(format!("{}.avd", device.avd))
            .join("jidr")
            .join(format!("ramdisk.magisk-{MAGISK_VERSION}.img"))
    }
}

/// Writes a zip of `entries` (`name`, contents; a name ending in `/` is a
/// folder) at `dir/name`.
pub fn zip_of(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
    use std::io::Write;
    let path = dir.join(name);
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (entry, body) in entries {
        if entry.ends_with('/') {
            zip.add_directory(*entry, opts).unwrap();
        } else {
            zip.start_file(*entry, opts).unwrap();
            zip.write_all(body).unwrap();
        }
    }
    zip.finish().unwrap();
    path
}

/// Jidr's own test module (`tests/fixtures/jidrtest-module`), zipped the way
/// Magisk expects: its files at the root of the zip.
pub fn test_module_zip(dir: &Path) -> PathBuf {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jidrtest-module");
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(&src)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect();
    files.sort();
    let entries: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    zip_of(dir, "jidrtest-module.zip", &entries)
}

/// Roots `name` with Magisk the way the CLI does for a local APK
/// (`--magisk <path>`): imports the fake APK and passes its SHA-256.
pub async fn to_magisk(env: &Env, name: &str) -> Value {
    let entry = env
        .call("cache.import", json!({ "path": env.apk }))
        .await
        .unwrap();
    let sha = entry["sha256"].as_str().unwrap().to_string();
    env.call(
        "root.set",
        json!({ "device": name, "mode": "magisk", "magisk_sha256": sha }),
    )
    .await
    .unwrap()
}

/// A file under `tests/fixtures`.
pub fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The SDK the emulator tests read: `JIDR_TEST_SDK`, by default Android
/// Studio's.
pub fn test_sdk() -> PathBuf {
    std::env::var_os("JIDR_TEST_SDK")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")))
        .unwrap()
}

/// The image the emulator tests boot: `JIDR_TEST_IMAGE`, by default API 31
/// `google_apis` for the host ABI.
pub fn test_image() -> String {
    std::env::var("JIDR_TEST_IMAGE").unwrap_or_else(|_| {
        let abi = if cfg!(target_arch = "aarch64") {
            "arm64-v8a"
        } else {
            "x86_64"
        };
        format!("system-images;android-31;google_apis;{abi}")
    })
}

/// Runs `method` on the emulator tests' daemon and panics, naming it, when
/// it fails.
pub async fn call(daemon: &Arc<Daemon>, ctx: &CallCtx, method: &str, params: Value) -> Value {
    let (p, _) = daemon.registry().get(method).unwrap();
    p.call(ctx, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// A daemon on the real emulator backend with the root provider, its Jidr
/// home at `home`.
pub fn emulator_daemon(home: &Path) -> Arc<Daemon> {
    Daemon::builder(
        DaemonConfig {
            paths: JidrPaths::under(home),
            studio_sdk: Some(test_sdk()),
            idle_timeout: None,
            sdk_repo: None,
        },
        Arc::new(jidr_backend::AospBackend::new()),
    )
    .provider(jidr_root::provider())
    .build()
    .unwrap()
}

/// The `root.set` params that root `device` with Magisk. An optional local
/// APK (`JIDR_TEST_MAGISK`) avoids the runtime download.
pub async fn magisk_params(daemon: &Arc<Daemon>, ctx: &CallCtx, device: &str) -> Value {
    let mut params = json!({ "device": device, "mode": "magisk" });
    if let Some(apk) = std::env::var_os("JIDR_TEST_MAGISK") {
        let entry = call(
            daemon,
            ctx,
            "cache.import",
            json!({ "path": apk.to_string_lossy() }),
        )
        .await;
        params["magisk_sha256"] = entry["sha256"].clone();
    }
    params
}

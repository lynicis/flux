use flux::cache::Cache;
use flux::lockfile::{LockSource, LockedPackage, Lockfile};
use flux::version::Version;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;

#[test]
fn upgrade_skips_versions_that_require_downgrading_a_shared_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cache = Cache::with_root(root.join("pub-cache"), false).unwrap();
    fs::create_dir_all(root.join("sdk/packages")).unwrap();
    fs::create_dir_all(root.join("sdk/bin/cache/dart-sdk")).unwrap();
    fs::write(root.join("sdk/bin/cache/dart-sdk/version"), "3.8.0\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let host = format!("http://{addr}");
    let mut registry = BTreeMap::new();
    for (name, releases) in [
        (
            "plugin",
            &[
                ("1.0.0", "^2.0.0"),
                ("1.1.0", "^2.0.0"),
                ("1.2.0", "^1.0.0"),
            ][..],
        ),
        ("shared", &[("1.0.0", ""), ("2.0.0", ""), ("2.1.0", "")][..]),
        ("other", &[("1.0.0", ""), ("1.1.0", "")][..]),
    ] {
        let versions: Vec<_> = releases.iter().map(|&(version, shared)| {
            let mut pubspec = json!({"name": name, "version": version, "environment": {"sdk": "^3.0.0"}});
            if !shared.is_empty() {
                pubspec["dependencies"] = json!({"shared": {"hosted": host, "version": shared}});
            }
            let package = cache.hosted_dir(name, version, Some(&host));
            fs::create_dir_all(&package).unwrap();
            fs::write(package.join("pubspec.yaml"), pubspec.to_string()).unwrap();
            json!({"version": version, "pubspec": pubspec, "archive_url": format!("{host}/{name}-{version}.tar.gz")})
        }).collect();
        registry.insert(
            format!("/api/packages/{name}"),
            json!({"name": name, "versions": versions}).to_string(),
        );
    }
    let server = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            if reader.read_line(&mut request).unwrap() == 0 {
                break; // Empty connection shuts down the fixture.
            }
            let path = request.split_whitespace().nth(1).unwrap();
            while reader.read_line(&mut String::new()).unwrap() > 2 {}
            let (status, body) = registry
                .get(path)
                .map_or(("404 Not Found", ""), |body| ("200 OK", body.as_str()));
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });

    let manifest = format!(
        "name: app\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  plugin: {{hosted: {host}, version: ^1.0.0}}\n  other: {{hosted: {host}, version: ^1.0.0}}\n"
    );
    let manifest_path = root.join("pubspec.yaml");
    fs::write(&manifest_path, &manifest).unwrap();
    let lock_path = root.join("pubspec.lock");
    let mut lock = Lockfile::default();
    for (name, version, label) in [
        ("plugin", "1.0.0", "direct main"),
        ("other", "1.0.0", "direct main"),
        ("shared", "2.0.0", "transitive"),
    ] {
        lock.packages.insert(
            name.into(),
            LockedPackage {
                name: name.into(),
                version: Version::parse(version).unwrap(),
                dependency: Some(label.into()),
                source: LockSource::Hosted {
                    name: name.into(),
                    url: host.clone(),
                    sha256: None,
                },
            },
        );
    }
    lock.write(&lock_path).unwrap();
    let flux = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_flux"))
            .current_dir(root)
            .env("FLUTTER_ROOT", root.join("sdk"))
            .env("PUB_CACHE", cache.root())
            .env("XDG_CACHE_HOME", root.join("flux-cache"))
            .env("NO_PROXY", "127.0.0.1")
            .args(args)
            .output()
            .unwrap()
    };
    let before = fs::read(&lock_path).unwrap();
    let preview = flux(&["upgrade", "plugin", "--dry-run"]);
    let after_preview = fs::read(&lock_path).unwrap();
    let applied = flux(&["upgrade"]);
    let upgraded_manifest = fs::read_to_string(&manifest_path).unwrap();
    let upgraded_lock = Lockfile::load(&lock_path).unwrap().unwrap();
    let before_conflict = fs::read(&lock_path).unwrap();
    fs::write(
        &manifest_path,
        manifest.replacen("version: ^1.0.0", "version: 1.2.0", 1),
    )
    .unwrap();
    let conflict = flux(&["upgrade"]);
    let after_conflict = fs::read(&lock_path).unwrap();
    let recovered = flux(&["get"]);
    drop(TcpStream::connect(addr).unwrap());
    server.join().unwrap();

    for output in [&preview, &applied, &recovered] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let preview = String::from_utf8(preview.stdout).unwrap();
    assert!(preview.contains("> plugin 1.1.0"), "{preview}");
    assert!(
        !preview.contains("> other ") && !preview.contains("> shared "),
        "{preview}"
    );
    assert_eq!(before, after_preview);
    assert_eq!(
        upgraded_lock.packages["plugin"].version,
        Version::new(1, 1, 0)
    );
    assert_eq!(
        upgraded_lock.packages["shared"].version,
        Version::new(2, 1, 0)
    );
    assert_eq!(
        upgraded_lock.packages["other"].version,
        Version::new(1, 1, 0)
    );
    assert_eq!(upgraded_manifest, manifest);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("flux get"));
    assert_eq!(before_conflict, after_conflict);
    let recovered_lock = Lockfile::load(&lock_path).unwrap().unwrap();
    assert_eq!(
        recovered_lock.packages["shared"].version,
        Version::new(1, 0, 0)
    );
}

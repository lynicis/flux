//! Process double for frontend_server, flutter_tester, impellerc and Dart hooks.
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn main() {
    let args: Vec<_> = env::args().collect();
    #[cfg(windows)]
    if args.get(1).is_some_and(|arg| arg == "--delegated-job") {
        std::process::Command::new(env::current_exe().unwrap())
            .args(["--delegated-descendant", &args[2]])
            .spawn()
            .unwrap();
        hold_connection(&args[2], b'W');
        return;
    }
    #[cfg(windows)]
    if args
        .get(1)
        .is_some_and(|arg| arg == "--delegated-descendant")
    {
        #[link(name = "Kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        extern "system" fn ignore_interrupt(_: u32) -> i32 {
            1
        }
        // SAFETY: the handler has the expected signature and is process-static.
        assert_ne!(
            unsafe { SetConsoleCtrlHandler(Some(ignore_interrupt), 1) },
            0
        );
        hold_connection(&args[2], b'D');
        return;
    }
    if args.get(1).is_some_and(|arg| arg == "--job-descendant") {
        hold_connection(&args[2], b'D');
        return;
    }
    if args.get(1).is_some_and(|arg| arg == "compile")
        || args.iter().any(|arg| arg.starts_with("--config="))
    {
        hook_dart(&args);
        return;
    }
    if args.iter().any(|arg| arg == "--iplr") {
        compile_shader(&args);
        return;
    }
    let mode = env::var("FAKE_SDK_MODE").unwrap_or_default();
    let compiler = args.iter().any(|arg| arg == "--incremental");
    let probe = if compiler {
        let cwd = env::current_dir().unwrap().canonicalize().unwrap();
        let packages = Path::new(option(&args, "--packages"));
        packages.parent().unwrap().canonicalize().unwrap() == cwd
    } else {
        env::var("APP_NAME").unwrap() == "flux_sdk_probe"
    };
    let phase = match (compiler, probe) {
        (true, true) => "probe-compiler",
        (true, false) => "suite-compiler",
        (false, true) => "probe-worker",
        (false, false) => "suite-worker",
    };
    let record = env::var_os("FAKE_SDK_RECORD").unwrap();
    append_entry(Path::new(&record), format!("{phase}\n").as_bytes());
    if let Some(pids) = env::var_os("FAKE_SDK_PROCESS_LOG") {
        append_entry(
            Path::new(&pids),
            format!("{phase} {}\n", std::process::id()).as_bytes(),
        );
    }
    if phase == "suite-worker"
        && let Some(order) = env::var_os("FAKE_SDK_SUITE_ORDER")
    {
        let suite = env::var_os("FLUX_TEST_SUITE").unwrap();
        let name = Path::new(&suite).file_name().unwrap().to_str().unwrap();
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(order)
            .unwrap();
        writeln!(log, "{name}").unwrap();
        if env::var("FAKE_SDK_FAIL_SUITE").as_deref() == Ok(name) {
            std::process::exit(41);
        }
    }
    if phase == "suite-worker"
        && let Ok(addr) = env::var("FAKE_SDK_WORKER_ADDRESS")
    {
        hold_connection(&addr, b'W');
    }
    if !compiler {
        let mut kernel = fs::File::open(args.last().unwrap()).unwrap();
        let mut magic = [0; 4];
        kernel.read_exact(&mut magic).unwrap();
        assert_eq!(magic, *b"\x90\xab\xcd\xef");
    }
    if phase == "suite-worker"
        && let Ok(addr) = env::var("FAKE_SDK_JOB_ADDRESS")
    {
        std::process::Command::new(env::current_exe().unwrap())
            .args(["--job-descendant", &addr])
            .spawn()
            .unwrap();
        hold_connection(&addr, b'W');
        std::process::exit(41);
    }
    if (mode == "stall-worker" && phase == "suite-worker")
        || (mode == "stall-probe" && phase == "probe-compiler")
    {
        fs::write(
            Path::new(&record).with_extension("pid"),
            std::process::id().to_string(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    if (mode == "reject-probe" && phase == "probe-worker")
        || (mode == "crash-worker" && phase == "suite-worker")
    {
        std::process::exit(41);
    }
    if compiler {
        if !probe
            && (mode == "crash-always"
                || (mode == "crash-once" && fs::remove_file("crash-compiler").is_ok()))
        {
            std::process::exit(41);
        }
        if !probe
            && let Ok(address) = env::var("FAKE_SDK_COMPILER_BARRIER")
            && (env::var_os("FAKE_SDK_BARRIER_ONCE").is_none()
                || OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(Path::new(&record).with_extension("entered-compiler"))
                    .is_ok())
        {
            hold_connection(&address, b'C');
        }
        compile(&args, probe, &mode)
    } else {
        if !probe && mode == "shared-helper-error" {
            let kernel = fs::read(args.last().unwrap()).unwrap();
            let compiled = std::str::from_utf8(&kernel[4..]).unwrap();
            let suite = env::var_os("FLUX_TEST_SUITE").unwrap();
            let name = Path::new(&suite).file_name().unwrap().to_str().unwrap();
            assert!(
                compiled.contains(name),
                "suite is absent from the compiled kernel"
            );
            assert!(!compiled.contains("_broken_test.dart"));
        }
        let mut lose_protocol = false;
        if phase == "suite-worker" && mode == "parallel-loss" {
            let suite = env::var_os("FLUX_TEST_SUITE").unwrap();
            let name = Path::new(&suite).file_name().unwrap().to_str().unwrap();
            let lost = Path::new("lost-started");
            let peer = Path::new("peer-started");
            let finished = Path::new("one-finished");
            match name {
                "a_lost_test.dart" => {
                    fs::write(lost, "").unwrap();
                    wait_for(peer);
                    lose_protocol = true;
                }
                "widget_test.dart" => {
                    fs::write(peer, "").unwrap();
                    wait_for(lost);
                }
                "z_peer_test.dart" => {
                    assert!(finished.is_file(), "more than two SDK workers were started");
                }
                _ => panic!("unexpected Test Suite {name}"),
            }
        }
        tester(
            &args,
            probe,
            lose_protocol,
            phase == "suite-worker" && mode == "parallel-loss",
        )
    }
}

fn compile_shader(args: &[String]) {
    assert!(args.iter().any(|arg| arg == "--runtime-stage-vulkan"));
    assert!(args.iter().any(|arg| arg == "--input-type=frag"));
    let option = |prefix: &str| {
        args.iter()
            .find_map(|arg| arg.strip_prefix(prefix))
            .unwrap()
    };
    let src = Path::new(option("--input="));
    let includes: Vec<_> = args
        .iter()
        .filter_map(|arg| arg.strip_prefix("--include="))
        .map(Path::new)
        .collect();
    assert_eq!(includes[0], src.parent().unwrap());
    assert!(includes[1].ends_with("shader_lib"));
    assert_eq!(includes.len(), 2);

    let sksl = args.iter().any(|arg| arg == "--sksl");
    let probe = !Path::new("pubspec.yaml").exists();
    let phase = if probe {
        assert_eq!(
            src.parent().unwrap().canonicalize().unwrap(),
            env::current_dir().unwrap().canonicalize().unwrap()
        );
        if sksl {
            "shader-probe"
        } else {
            "shader-probe-vulkan"
        }
    } else if sksl {
        "shader-sksl"
    } else {
        "shader-vulkan"
    };
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(env::var_os("FAKE_SDK_RECORD").unwrap())
        .unwrap()
        .write_all(format!("{phase}\n").as_bytes())
        .unwrap();
    let mode = env::var("FAKE_SHADER_MODE").unwrap_or_default();
    if probe && mode == "stall-probe" {
        std::thread::sleep(Duration::from_secs(8));
    }
    if mode == "reject-iplr" {
        eprintln!("Unknown flag: --iplr");
        std::process::exit(2);
    }
    let output = option("--sl=");
    if mode == "bad-iplr" {
        fs::write(output, "uncompiled GLSL").unwrap();
        return;
    }
    if !probe && let Ok(address) = env::var("FAKE_SHADER_BARRIER") {
        hold_connection(&address, b'S');
    }
    fs::write(option("--spirv="), "compiler sidecar").unwrap();
    let source = shader_source(fs::read_to_string(src).unwrap(), &includes);
    if source.starts_with("#error") {
        eprintln!("invalid project shader");
        std::process::exit(3);
    }
    if sksl && (mode == "retry" || !probe && mode == "fail") {
        fs::write(output, "partial shader").unwrap();
        if probe {
            eprintln!("probe SkSL error");
        } else {
            eprintln!("first SkSL error");
        }
        std::process::exit(2);
    }
    if !probe && mode == "fail" {
        eprintln!("second Vulkan error");
        std::process::exit(3);
    }
    let mut bytes = b"\x08\0\0\0IPLR".to_vec();
    bytes.extend(if sksl {
        b"sksl ".as_slice()
    } else {
        b"vulkan "
    });
    bytes.extend(source.bytes());
    fs::write(output, bytes).unwrap();
}

fn shader_source(source: String, includes: &[&Path]) -> String {
    if let Some(name) = source
        .strip_prefix("#include <")
        .and_then(|rest| rest.split_once('>'))
        .map(|(name, _)| name)
    {
        let dependency = std::iter::once(Path::new("."))
            .chain(includes.iter().copied())
            .filter_map(|directory| fs::read_to_string(directory.join(name)).ok())
            .find(|text| !text.is_empty())
            .unwrap();
        shader_source(dependency, includes)
    } else {
        source
    }
}

fn hook_dart(args: &[String]) {
    let parameter = |prefix: &str| {
        args.iter()
            .find_map(|argument| argument.strip_prefix(prefix))
            .unwrap()
    };
    let cwd = env::current_dir().unwrap();
    if args[1] == "compile" {
        assert_eq!(args[2], "kernel");
        if env::var_os("FAKE_SDK_HOOK_TOOLS_UNSUPPORTED").is_some() {
            eprintln!("unsupported fixture Dart kernel option");
            std::process::exit(64);
        }
        assert!(Path::new(parameter("--packages=")).is_file());
        assert!(Path::new(args.last().unwrap()).is_file());
        let escape = |path: &str| path.replace('\\', "\\\\").replace(' ', "\\ ");
        let kernel = parameter("--output=");
        let source = args.last().unwrap();
        let is_probe = Path::new(source).file_name().unwrap() == "hook_probe.dart";
        let dep = if is_probe {
            fs::write(kernel, b"hook probe kernel").unwrap();
            String::new()
        } else {
            let imported = cwd.parent().unwrap().join("imported path.dart");
            let bytes = fs::read(&imported).unwrap_or_else(|error| {
                eprintln!("fixture Dart import could not be read: {error}");
                std::process::exit(1);
            });
            fs::write(kernel, bytes).unwrap();
            if let Ok(address) = fs::read_to_string(cwd.join(".dart_tool/hook-compile-barrier")) {
                hold_connection(&address, b'K');
            }
            format!(" {}", escape(imported.to_str().unwrap()))
        };
        fs::write(
            parameter("--depfile="),
            format!("{}: {}{dep}\n", escape(kernel), escape(source)),
        )
        .unwrap();
        return;
    }
    assert!(Path::new(parameter("--packages=")).is_file());
    assert!(Path::new(&args[2]).is_file());
    let input = Path::new(parameter("--config="));
    if input.file_name().unwrap() == "hook-probe-result" {
        fs::write(input, "hooks protocol ok").unwrap();
        return;
    }
    let controls = cwd.join(".dart_tool");
    append_entry(&controls.join("hook-entries"), b"build\n");
    let mode = fs::read_to_string(controls.join("hook-mode")).unwrap_or_default();
    if mode.starts_with("hold") {
        let address = fs::read_to_string(controls.join("hook-barrier")).unwrap();
        hold_connection(&address, b'H');
    }
    if matches!(mode.as_str(), "fail" | "hold-fail") {
        eprintln!("fixture hook failed");
        std::process::exit(1);
    }
    let external = cwd.parent().unwrap().join("external input");
    let external_value = if mode == "ignore-external" {
        "not used".to_owned()
    } else {
        fs::read_to_string(&external).unwrap()
    };
    if mode == "pause-after-read" {
        let address = fs::read_to_string(controls.join("hook-barrier")).unwrap();
        hold_connection(&address, b'H');
    }
    let mut contents = format!(
        "{}:{}:{}",
        external_value,
        fs::read_to_string(&args[2]).unwrap(),
        if cwd.join("src/new.c").is_file() {
            "new C"
        } else {
            "base"
        }
    );
    let wire = fs::read_to_string(input).unwrap();
    fs::write(controls.join("hook-wire"), &wire).unwrap();
    for value in ["old-define", "new-define"] {
        if wire.contains(&format!(r#""marker":"{value}""#)) {
            contents.push(':');
            contents.push_str(value);
        }
    }
    if let Ok(tool) = fs::read_to_string(controls.join("expected-tool")) {
        assert!(
            wire.contains("\"c_compiler\":") && wire.contains(&tool),
            "{wire}"
        );
        contents.push(':');
        contents.push_str(&fs::read_to_string(tool).unwrap());
    }
    let result = input.parent().unwrap();
    let file = result.join("shared/generated.txt");
    fs::write(&file, contents).unwrap();
    let quote = |path: &Path| {
        path.to_str()
            .unwrap()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    };
    if let Ok(output) = fs::read_to_string(controls.join("hook-output")) {
        fs::write(
            result.join("output.json"),
            output.replace("$DATA", &quote(&file)),
        )
        .unwrap();
        return;
    }
    let dependencies = if mode == "ignore-external" {
        String::new()
    } else {
        format!(r#""{}""#, quote(&external))
    };
    fs::write(
        result.join("output.json"),
        format!(
            r#"{{"timestamp":"2026-01-01 00:00:00.000","status":"success","assets":[{{"type":"data_assets/data","encoding":{{"package":"example","name":"generated.txt","file":"{}"}}}}],"dependencies":[{dependencies}]}}"#,
            quote(&file),
        ),
    )
    .unwrap();
}

fn append_entry(path: &Path, entry: &[u8]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(entry).unwrap();
    file.sync_data().unwrap();
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !path.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "peer worker was not started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn hold_connection(addr: &str, ready: u8) {
    let mut socket = TcpStream::connect(addr).unwrap();
    socket.write_all(&[ready]).unwrap();
    let _ = socket.read(&mut [0]);
}

fn option<'a>(args: &'a [String], name: &str) -> &'a str {
    let index = args.iter().position(|arg| arg == name).unwrap();
    &args[index + 1]
}

fn bootstrap_path(entry: &str) -> PathBuf {
    let (path, absolute) = match entry.strip_prefix("///") {
        Some(path) => (path, !cfg!(windows)),
        None => (entry, false),
    };
    let mut bytes = Vec::new();
    if absolute {
        bytes.push(b'/');
    }
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        bytes.push(if byte == b'%' {
            let high = char::from(input.next().unwrap()).to_digit(16).unwrap();
            let low = char::from(input.next().unwrap()).to_digit(16).unwrap();
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    PathBuf::from(String::from_utf8(bytes).unwrap())
}

fn compile(args: &[String], probe: bool, mode: &str) {
    assert!(args.iter().any(|arg| arg == "--target=flutter"));
    assert!(args.iter().any(|arg| arg == "--enable-asserts"));
    assert!(
        Path::new(option(args, "--sdk-root"))
            .join("platform_strong.dill")
            .exists()
    );
    assert!(Path::new(option(args, "--packages")).exists());
    let kernel = option(args, "--output-dill");
    let _lease = (!probe && matches!(mode, "shared-helper-error" | "application-compile-error"))
        .then(|| {
            let record = env::var_os("FAKE_SDK_RECORD").unwrap();
            let lease = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(Path::new(&record).with_extension("compiler-lock"))
                .unwrap();
            lease
                .try_lock()
                .expect("previous frontend_server is still alive");
            lease
        });
    let mut lines = io::stdin().lock().lines().map(Result::unwrap);
    let first = lines.next().unwrap();
    let entry = first.strip_prefix("compile file:").unwrap();
    if !probe && mode == "compile-error" {
        println!(
            "result fake\ntest/widget_test.dart:5: Error: fixture compilation diagnostic\nfake\nfake {kernel} 1"
        );
        io::stdout().flush().unwrap();
        return;
    }
    if !probe && mode == "application-compile-error" {
        println!(
            "result fake\ntest/widget_test.dart:5:1: Error: fixture Test Suite diagnostic\npackage:example/bad.dart:1:1: Error: fixture application diagnostic\nfake\nfake {kernel} 2"
        );
        io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let compiled = if !probe && mode == "shared-helper-error" {
        let source = fs::read_to_string(bootstrap_path(entry)).unwrap();
        if source.contains("_broken_test.dart") {
            println!(
                "result fake\ntest/helper.dart:1:5: Error: fixture shared helper diagnostic\nfake\nfake {kernel} 1"
            );
            io::stdout().flush().unwrap();
            // A new attempt must not start before the old compiler has been retired.
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        Some(source)
    } else {
        None
    };
    let magic = if !probe && mode == "corrupt-kernel" {
        b"junk"
    } else {
        b"\x90\xab\xcd\xef"
    };
    if !probe && let Ok(address) = env::var("FAKE_SDK_COMPILE_ADDRESS") {
        hold_connection(&address, b'C');
    }
    fs::write(kernel, magic).unwrap();
    if let Some(source) = compiled {
        OpenOptions::new()
            .append(true)
            .open(kernel)
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
    }
    if !probe && let Ok(bytes) = env::var("FAKE_SDK_KERNEL_BYTES") {
        OpenOptions::new()
            .write(true)
            .open(kernel)
            .unwrap()
            .set_len(bytes.parse().unwrap())
            .unwrap();
    }
    println!("result fake\nfake\n+file:{entry}");
    if !probe && mode != "incomplete-dependencies" {
        let source = fs::read_to_string(bootstrap_path(entry)).unwrap();
        for line in source.lines() {
            if let Some((uri, _)) = line
                .strip_prefix("import \"file:")
                .and_then(|line| line.split_once('"'))
            {
                println!("+file:{uri}");
            }
        }
    }
    if !probe && let Ok(uri) = env::var("FAKE_SDK_DEPENDENCY") {
        println!("+{uri}\n+package:removed/missing.dart\n-package:removed/missing.dart");
    }
    println!("fake {kernel} 0");
    io::stdout().flush().unwrap();
    if probe {
        assert_eq!(lines.next().unwrap(), "accept");
        assert_eq!(lines.next().unwrap(), "reset");
        let recompile = lines.next().unwrap();
        let (entrypoint, boundary) = recompile
            .strip_prefix("recompile ")
            .unwrap()
            .rsplit_once(' ')
            .unwrap();
        assert_eq!(entrypoint, format!("file:{entry}"));
        let changed = lines.next().unwrap();
        assert!(changed.starts_with("file:"));
        assert_eq!(lines.next().unwrap(), boundary);
        let added = entrypoint.rsplit_once('/').unwrap().0;
        println!("result fake2\nfake2");
        if mode != "missing-delta" {
            println!("+{added}/probe_ready.dart");
        }
        println!("fake2 {kernel} 0");
        io::stdout().flush().unwrap();
    }
    let mut expected = env::var("FAKE_SDK_DEPENDENCY").ok();
    let mut next_dependency = env::var("FAKE_SDK_NEW_DEPENDENCY").ok();
    while let Some(command) = lines.next() {
        if command == "quit" {
            return;
        }
        assert!(
            !probe && matches!(mode, "resident" | "shared-helper-error"),
            "{command}"
        );
        assert_eq!(command, "accept");
        assert_eq!(lines.next().unwrap(), "reset");
        let Some(command) = lines.next() else {
            return;
        };
        let (entrypoint, boundary) = command
            .strip_prefix("recompile ")
            .unwrap()
            .rsplit_once(' ')
            .unwrap();
        assert_eq!(entrypoint, format!("file:{entry}"));
        let changed = lines.next().unwrap();
        assert_eq!(Some(&changed), expected.as_ref());
        assert_eq!(lines.next().unwrap(), boundary);
        OpenOptions::new()
            .append(true)
            .open(env::var_os("FAKE_SDK_RECORD").unwrap())
            .unwrap()
            .write_all(b"suite-recompile\n")
            .unwrap();
        if fs::read_to_string(bootstrap_path(changed.strip_prefix("file:").unwrap()))
            .is_ok_and(|text| text == "fixture diagnostic")
        {
            println!(
                "result fake2\nlib/broken.dart:1:1: Error: fixture resident diagnostic\nfake2\nfake2 {kernel} 1"
            );
            io::stdout().flush().unwrap();
            return;
        }
        fs::write(kernel, magic).unwrap();
        println!("result fake2\nfake2");
        if let Some(next) = next_dependency.take() {
            println!("-{changed}\n+{next}");
            expected = Some(next);
        }
        println!("fake2 {kernel} 0");
        io::stdout().flush().unwrap();
    }
}

fn tester(args: &[String], probe: bool, lose_protocol: bool, parallel: bool) {
    assert_eq!(env::var("FLUTTER_TEST").unwrap(), "true");
    assert!(Path::new(&env::var_os("FONTCONFIG_FILE").unwrap()).is_file());
    let bundle = env::var("UNIT_TEST_ASSETS").unwrap();
    assert!(
        args.iter()
            .any(|arg| arg == &format!("--flutter-assets-dir={bundle}"))
    );
    if let Some(capture) = env::var_os("FAKE_SDK_BUNDLE_CAPTURE") {
        if env::var("APP_NAME").unwrap() != "flux_sdk_probe" {
            fs::write(capture, &bundle).unwrap();
            if let Some(path_capture) = env::var_os("FAKE_SDK_PATH_CAPTURE") {
                fs::write(path_capture, env::var("PATH").unwrap()).unwrap();
            }
            if let Ok(address) = env::var("FAKE_SDK_BUNDLE_READER") {
                hold_connection(&address, b'R');
            }
        }
    } else {
        assert_eq!(
            fs::read(Path::new(&bundle).join("AssetManifest.bin")).unwrap(),
            [13, 0]
        );
        assert_eq!(
            fs::read_to_string(Path::new(&bundle).join("FontManifest.json")).unwrap(),
            "[]"
        );
    }
    assert!(args.iter().any(|arg| {
        arg.strip_prefix("--icu-data-file-path=")
            .is_some_and(|path| Path::new(path).is_file())
    }));
    let port = env::var("SERVER_PORT").unwrap();
    let token = env::var("FLUX_TEST_TOKEN").unwrap();
    let mut socket = BufReader::new(TcpStream::connect(format!("127.0.0.1:{port}")).unwrap());
    socket
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket.get_mut(), "GET /{token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
    let mut headers = String::new();
    loop {
        let start = headers.len();
        assert_ne!(socket.read_line(&mut headers).unwrap(), 0);
        if &headers[start..] == "\r\n" {
            break;
        }
    }
    assert!(headers.starts_with("HTTP/1.1 101 "));
    assert!(headers.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
    let initial = String::from_utf8(receive(&mut socket)).unwrap();
    assert!(initial.contains("\"type\":\"initial\""));
    let discovery = r#"[0,{"type":"success","root":{"type":"group","name":"","metadata":{},"setUpAll":null,"tearDownAll":null,"entries":[{"type":"test","name":"fixture case","metadata":{},"channel":1}]}}]"#;
    if probe {
        let abi = env::var("FAKE_SDK_PROBE_ABI").unwrap_or_else(|_| {
            let arch = match env::consts::ARCH {
                "aarch64" => "arm64",
                "x86_64" => "x64",
                arch => arch,
            };
            format!("{}_{arch}", env::consts::OS)
        });
        let discovery = discovery.replace("fixture case", &format!("Flux SDK probe ABI {abi}"));
        send(&mut socket, 1, discovery.as_bytes());
    } else if let Ok(name) = env::var("FAKE_SDK_CASE_NAME") {
        send(
            &mut socket,
            1,
            discovery.replace("fixture case", &name).as_bytes(),
        );
    } else {
        send(&mut socket, 1, discovery.as_bytes());
    }
    assert_eq!(
        receive(&mut socket),
        br#"[2,{"channel":1,"command":"run"}]"#
    );
    if lose_protocol {
        fs::write("one-finished", "").unwrap();
        send(&mut socket, 8, &[3, 232]);
        assert_eq!(receive(&mut socket), [3, 232]);
        return;
    }
    send(
        &mut socket,
        1,
        br#"[2,{"type":"state-change","status":"running","result":"success"}]"#,
    );
    send(
        &mut socket,
        1,
        br#"[2,{"type":"state-change","status":"complete","result":"success"}]"#,
    );
    send(&mut socket, 1, br#"[2,{"type":"complete"}]"#);
    assert_eq!(receive(&mut socket), br#"[0,{"type":"close"}]"#);
    send(&mut socket, 1, b"[0]");
    if parallel {
        fs::write("one-finished", "").unwrap();
    }
    send(&mut socket, 8, &[3, 232]);
    assert_eq!(receive(&mut socket), [3, 232]);
}

fn receive(io: &mut impl Read) -> Vec<u8> {
    let mut head = [0; 2];
    io.read_exact(&mut head).unwrap();
    assert!([0x81, 0x88].contains(&head[0]));
    let len = if head[1] == 126 {
        let mut extended = [0; 2];
        io.read_exact(&mut extended).unwrap();
        u16::from_be_bytes(extended) as usize
    } else {
        assert!(head[1] <= 125);
        head[1] as usize
    };
    let mut bytes = vec![0; len];
    io.read_exact(&mut bytes).unwrap();
    bytes
}

fn send(socket: &mut BufReader<TcpStream>, opcode: u8, payload: &[u8]) {
    let mut frame = vec![0x80 | opcode];
    if payload.len() > 125 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | payload.len() as u8);
    }
    let mask = [3, 1, 4, 1];
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    socket.get_mut().write_all(&frame).unwrap();
}

//! Process double for the SDK's frontend_server and flutter_tester executables.
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

fn main() {
    let args: Vec<_> = env::args().collect();
    if args.get(1).is_some_and(|arg| arg == "--job-descendant") {
        hold_connection(&args[2], b'D');
        return;
    }
    let mode = env::var("FAKE_SDK_MODE").unwrap_or_default();
    let compiler = args.iter().any(|arg| arg == "--incremental");
    let probe = if compiler {
        let cwd = env::current_dir().unwrap();
        Path::new(option(&args, "--packages")).parent() == Some(cwd.as_path())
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
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&record)
            .unwrap(),
        "{phase}"
    )
    .unwrap();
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
        compile(&args, probe, &mode)
    } else {
        tester(&args)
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
    let magic = if !probe && mode == "corrupt-kernel" {
        b"junk"
    } else {
        b"\x90\xab\xcd\xef"
    };
    fs::write(kernel, magic).unwrap();
    println!("result fake\nfake\n+file:{entry}\nfake {kernel} 0");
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
    assert_eq!(lines.next().unwrap(), "quit");
}

fn tester(args: &[String]) {
    assert_eq!(env::var("FLUTTER_TEST").unwrap(), "true");
    assert!(Path::new(&env::var_os("FONTCONFIG_FILE").unwrap()).is_file());
    let bundle = env::var("UNIT_TEST_ASSETS").unwrap();
    assert!(
        args.iter()
            .any(|arg| arg == &format!("--flutter-assets-dir={bundle}"))
    );
    assert_eq!(
        fs::read(Path::new(&bundle).join("AssetManifest.bin")).unwrap(),
        [13, 0]
    );
    assert_eq!(
        fs::read_to_string(Path::new(&bundle).join("FontManifest.json")).unwrap(),
        "[]"
    );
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
    send(&mut socket, 1, br#"[0,{"type":"success","root":{"type":"group","name":"","metadata":{},"setUpAll":null,"tearDownAll":null,"entries":[{"type":"test","name":"fixture case","metadata":{},"channel":1}]}}]"#);
    assert_eq!(
        receive(&mut socket),
        br#"[2,{"channel":1,"command":"run"}]"#
    );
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

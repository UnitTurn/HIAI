//! Synthetic CLI only. The local test supplies a one-use loopback port for
//! the pipe adapter. It never connects to a real host or runs the cue.
use std::{
    env, fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
};
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert!(!args.iter().any(|a| a.contains("private-body")));
    if args == ["app-server", "proxy"] {
        let Ok(port) = env::var("HIAI_TEST_PIPE_PORT") else {
            // Reproduce an unsupported proxy that exits before Upgrade.
            // Its private diagnostic must not be echoed by the sender.
            eprintln!("synthetic-only-proxy-error");
            std::process::exit(1);
        };
        let mut stream =
            TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse::<u16>().unwrap())).unwrap();
        let mut output = stream.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut output);
        });
        let mut buf = [0u8; 8192];
        let mut out = std::io::stdout().lock();
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).unwrap();
            out.flush().unwrap();
        }
        return;
    }
    assert_eq!(&args[..2], ["queue", "--thread"]);
    assert_eq!(args[3], "--message");
    assert_eq!(args.len(), 5);
    let path = env::current_exe()
        .unwrap()
        .with_file_name(format!("cue-{}", std::process::id()));
    fs::write(path, &args[4]).unwrap();
    println!(
        "Queued message 01234567-abcd-4abc-8000-123456789abc for thread {}.",
        args[2]
    );
}

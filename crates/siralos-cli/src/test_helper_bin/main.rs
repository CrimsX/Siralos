//! Tiny test-only helper image for launcher integration tests.
//!
//! Built by Cargo during the normal workspace build phase, so tests never
//! spawn a compiler or linker. It speaks the self-build health protocol
//! (version, help, one headless turn), holds on stdin for the running image
//! tests, forwards report data, exits with a requested code, and performs
//! stage/commit journal writes for the process kill-point tests.

use std::io::{BufRead, Read, Write};
use std::time::Duration;

fn self_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_name().map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--stage-journal-hold")
        && args.len() == 4
    {
        let journal = std::path::Path::new(&args[1]);
        let bytes = std::fs::read(&args[2]).expect("journal bytes");
        let parent = journal.parent().expect("journal parent");
        let staged =
            parent.join(format!(".journal-hold-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .expect("staged journal");
        file.write_all(&bytes).expect("staged bytes");
        file.sync_all().expect("staged sync");
        drop(file);
        std::fs::write(&args[3], b"staged").expect("marker");
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if args.first().map(String::as_str) == Some("--commit-journal-hold")
        && args.len() == 5
    {
        let journal = std::path::Path::new(&args[1]);
        let bytes = std::fs::read(&args[3]).expect("journal bytes");
        if args[2] == "-" {
            assert!(!journal.exists(), "expected an absent journal");
        } else {
            let expected = std::fs::read(&args[2]).expect("expected bytes");
            let current = std::fs::read(journal).expect("current journal");
            assert_eq!(current, expected, "journal changed before commit");
        }
        let parent = journal.parent().expect("journal parent");
        let staged =
            parent.join(format!(".journal-hold-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .expect("staged journal");
        file.write_all(&bytes).expect("staged bytes");
        file.sync_all().expect("staged sync");
        drop(file);
        std::fs::rename(&staged, journal).expect("commit journal");
        std::fs::write(&args[4], b"committed").expect("marker");
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if args == ["--version"] {
        println!("siralos 0.1.0");
        return;
    }
    if args == ["--help"] {
        println!("USAGE: siralos-test-helper");
        return;
    }
    if args == ["--print", "hello", "--json"] {
        println!(
            "{{\"failure\":null,\"cancelled\":false,\"answer\":\"hello\"}}"
        );
        return;
    }
    if args.first().map(String::as_str) == Some("--exit") {
        let code: i32 =
            args.get(1).and_then(|value| value.parse().ok()).unwrap_or(9);
        std::process::exit(code);
    }
    if args == ["--hold"] {
        println!("READY");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        println!("RELEASED");
        return;
    }
    if args.first().map(String::as_str) == Some("--report") {
        for (index, arg) in args.iter().enumerate() {
            println!("ARG:{index}:{arg}");
        }
        if let Ok(value) = std::env::var("SIRALOS_TEST_ENV") {
            println!("ENV:{value}");
        }
        let mut input = String::new();
        let _ = std::io::stdin().read_to_string(&mut input);
        println!("STDIN:{input}");
        eprintln!("STDERR:helper");
        println!("SELF:{}", self_name());
        return;
    }
    println!("SELF:{}", self_name());
    for arg in args {
        println!("ARG:{arg}");
    }
}

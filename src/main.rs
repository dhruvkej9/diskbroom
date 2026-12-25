mod cache;
mod clean;
mod hub;
mod ids;
mod pool;
mod remote;
mod rules;
mod scan;
mod smart;
mod system;
mod tui;
mod update;
mod vault;
mod watch;

use std::io::{BufRead, BufWriter, Write};
use std::path::PathBuf;

#[cfg(not(test))]
#[global_allocator]
static ALLOC: pool::Pool = pool::Pool;

const HELP: &str = "\
diskbroom - see what fills your servers' disks and clean it from a web page or the terminal

  diskbroom [serve]        start the web page
    --listen ADDR          default 127.0.0.1:7373
    --data DIR             default ~/.local/share/diskbroom
    --no-login             no access token; only behind a proxy that checks who you are
    --public-host NAME     host name that proxy uses (repeatable), needed with --no-login
  diskbroom tui            the same in this terminal
  diskbroom token          print the access token
  diskbroom status         what runs, and the last update; ends with 1 if something is broken
  diskbroom update         install the newest release now (needs root)
  diskbroom update on|off  automatic updates (needs root)
  diskbroom agent scan     scan this machine, JSON to stdout
  diskbroom agent scan full  the same, but reads every file again
  diskbroom agent watch    remember which folders change, for faster quick scans (needs root)
  diskbroom --version
";

/// Streams any Serializable JSON object directly to stdout (one line per object, zero intermediate DOM).
fn emit<T: serde::Serialize + ?Sized>(v: &T) {
    let stdout = std::io::stdout();
    let mut out = BufWriter::with_capacity(64 << 10, stdout.lock());
    if serde_json::to_writer(&mut out, v).is_err() || out.write_all(b"\n").is_err() || out.flush().is_err() {
        std::process::exit(1);
    }
}

fn agent(args: &[String]) {
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("PATH", system::native_path(&std::env::var("PATH").unwrap_or_default())) };
    match args.first().map(String::as_str) {
        Some("scan") => {
            // SAFETY: no other thread runs yet.
            unsafe { pool::turn_on() };
            system::be_nice();
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            if let Err(e) = scan::run(cpus.clamp(2, 4), args.get(1).is_some_and(|a| a == "full"), |v| emit(v)) {
                fail(&e);
            }
        }
        Some("folder") => {
            // SAFETY: no other thread runs yet.
            unsafe { pool::turn_on() };
            system::be_nice();
            let line = std::io::stdin().lock().lines().map_while(Result::ok).find(|l| l.starts_with('{'));
            let req: serde_json::Value = line.and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default();
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            if let Err(e) = scan::folder(cpus.clamp(2, 4), std::path::Path::new(req["path"].as_str().unwrap_or("")), |v| emit(v)) {
                emit(&serde_json::json!({"t": "folder", "error": e}));
            }
        }
        Some("clean") => {
            system::be_nice();
            // Skips a sudo password line that sudo did not need to read.
            let line = std::io::stdin().lock().lines().map_while(Result::ok).find(|l| l.starts_with('{'));
            match line.map(|l| serde_json::from_str(&l)) {
                Some(Ok(req)) => clean::run(req, emit),
                _ => fail("bad request"),
            }
        }
        Some("probes") => {
            system::be_nice();
            system::refresh_probes();
        }
        Some("watch") => {
            if let Err(e) = watch::run() {
                fail(&format!("diskbroom watch: {e}"));
            }
        }
        _ => fail(HELP),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2);
}

fn main() {
    // ssh starts this program again to ask for the password it needs.
    if let Ok(secret) = std::env::var(remote::ASKPASS_ENV) {
        println!("{secret}");
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = hub::Config {
        listen: "127.0.0.1:7373".into(),
        data: std::env::var_os("HOME").map_or("/var/lib".into(), PathBuf::from).join(".local/share/diskbroom"),
        login: true,
        hosts: vec![],
    };
    let mut it = args.iter();
    let (mut show_token, mut screen) = (false, false);
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_else(|| fail(&format!("{a} needs a value")));
        match a.as_str() {
            "agent" => return agent(&args[1..]),
            "update" => return update::run(&args[1..]).unwrap_or_else(|e| fail(&format!("diskbroom: {e}"))),
            "status" => std::process::exit(!update::status() as i32),
            "serve" => {}
            "tui" => screen = true,
            "token" => show_token = true,
            "--listen" => cfg.listen = value(),
            "--data" => cfg.data = value().into(),
            "--no-login" => cfg.login = false,
            "--public-host" => cfg.hosts.push(value()),
            "-V" | "--version" => return println!("diskbroom {}", update::version()),
            "-h" | "--help" => return print!("{HELP}"),
            _ => fail(&format!("unknown option {a}\n\n{HELP}")),
        }
    }
    let r = if show_token {
        hub::token(&cfg.data).map(|t| println!("{t}"))
    } else if screen {
        tui::run(cfg)
    } else {
        hub::serve(cfg, None)
    };
    if let Err(e) = r {
        fail(&format!("diskbroom: {e}"));
    }
}

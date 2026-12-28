// Native Windows stand-ins for SSH and the browser launcher in integration tests.
use std::process::{Command, exit};

fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let name = exe.file_stem().unwrap().to_string_lossy();
    if name.eq_ignore_ascii_case("cmd") {
        let url = std::env::var("SPACEMUX_BROWSER_URL").expect("browser URL");
        let args = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
        assert!(args.contains("start"), "unexpected browser command: {args}");
        std::fs::write(dir.parent().unwrap().join("opened"), format!("{url}\n")).unwrap();
        return;
    }

    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::fs::write(read("ssh-log"), args.join("\n") + "\n").unwrap();
    if args.iter().any(|a| a == "broken-host") {
        eprintln!("ssh connection refused");
        exit(255);
    }
    let status = Command::new(read("ssh-bin"))
        .env("SPACEMUX_SOCKET", read("ssh-socket"))
        .env("SPACEMUX_HOME", read("ssh-home"))
        .arg("rpc")
        .arg(args.last().unwrap())
        .status()
        .unwrap();
    exit(status.code().unwrap_or(1));
}

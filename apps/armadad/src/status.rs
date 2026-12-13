//! A short-lived status command. Only the inherited run socket is
//! eligible. Never fall back to the operator socket or print an error.
use olo_armada_core::engine::status;
use olo_armada_proto::{CallerContext, CliKind, ENV_SOCK, Request, ResponseData, RpcEnvelope, RpcReply};
use std::{io::Read, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::{Instant, timeout_at},
};

const INPUT: u64 = 256 << 10;
const OUTPUT: u64 = 4096;
const BUDGET: Duration = Duration::from_millis(50);
const REPORT: Duration = Duration::from_millis(15);

fn columns() -> usize {
    let mut size = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    if let Ok(tty) = std::fs::File::open("/dev/tty") {
        use std::os::fd::AsRawFd;
        // SAFETY: tty is open and TIOCGWINSZ writes one winsize.
        if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size) } == 0 && size.ws_col > 0 {
            return usize::from(size.ws_col);
        }
    }
    std::env::var("COLUMNS").ok().and_then(|s| s.parse().ok()).unwrap_or(80)
}

fn tr(english: &'static str) -> &'static str {
    let code = ["OLO_LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty())).unwrap_or_default();
    let code = code.split('.').next().unwrap_or_default().replace('_', "-");
    let code = match code.as_str() {
        "zh-TW" | "zh-HK" => "zh-Hant",
        _ => &code,
    };
    let translations: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/quota_words.rs"));
    translations.iter().find(|(name, _)| *name == code).or_else(|| translations.iter().find(|(name, _)| name.split('-').next() == code.split('-').next())).map_or(english, |(_, v)| *v)
}

async fn report(path: &Path, value: serde_json::Value) -> Option<(olo_armada_proto::Asker, String)> {
    let env = RpcEnvelope { id: 1, caller: CallerContext::default(), request: Request::AgentHook { harness: CliKind::Command, report: value } };
    let mut line = serde_json::to_vec(&env).ok()?;
    if line.len() > OUTPUT as usize {
        return None;
    }
    line.push(b'\n');
    let socket = UnixStream::connect(path).await.ok()?.into_std().ok()?;
    let peer = status::daemon(&socket)?;
    let mut stream = UnixStream::from_std(socket).ok()?;
    stream.write_all(&line).await.ok()?;
    let mut answer = Vec::new();
    BufReader::new(stream.take(OUTPUT)).read_until(b'\n', &mut answer).await.ok()?;
    let RpcReply { ok: true, data: Some(ResponseData::HookAnswer { stdout }), .. } = serde_json::from_slice(&answer).ok()? else { return None };
    Some((peer, stdout?))
}

async fn tail(command: &str, input: &[u8]) -> Option<String> {
    let mut child = tokio::process::Command::from(olo_armada_proto::fds::command("/bin/sh"))
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut pipe = child.stdin.take()?;
    let mut output = child.stdout.take()?.take(OUTPUT + 1);
    let mut bytes = Vec::new();
    let send = async move {
        let _ = pipe.write_all(input).await;
    };
    let read = async {
        output.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > OUTPUT as usize {
            return None;
        }
        child.wait().await.ok()?.success().then_some(())
    };
    let (_, ok) = tokio::join!(send, read);
    ok?;
    String::from_utf8(bytes).ok()
}

async fn display(prefix: &str, width: usize, end: Instant, extra: impl Future<Output = Option<String>>) -> String {
    let suffix = timeout_at(end, extra).await.ok().flatten().unwrap_or_default();
    status::fit(prefix, &suffix, width)
}

pub(super) fn run(program: &str) -> i32 {
    let end = Instant::now() + BUDGET;
    let missing = tr("Quota unavailable");
    let Some(cli @ (CliKind::Claude | CliKind::Antigravity)) = CliKind::parse(program) else {
        return 0;
    };
    let width = columns();
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        println!("{missing}");
        return 0;
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = std::thread::Builder::new().name("status-input".into()).spawn(move || {
        let mut bytes = Vec::new();
        if std::io::stdin().lock().take(INPUT + 1).read_to_end(&mut bytes).is_ok() && bytes.len() as u64 <= INPUT {
            let _ = tx.send(bytes);
        }
    });
    runtime.block_on(async {
        let Ok(Ok(bytes)) = timeout_at(end, rx).await else {
            println!("{missing}");
            return;
        };
        let bucket = if cli == CliKind::Claude { "account".to_owned() } else { std::env::var("OLO_ARMADA_QUOTA_BUCKET").unwrap_or_default() };
        let (prefix, value) = status::measure(cli, &bucket, &bytes, olo_armada_proto::now_ms(), missing);
        let extra = async {
            let socket = std::env::var_os(ENV_SOCK)?;
            let (peer, receipt) = timeout_at(end.min(Instant::now() + REPORT), report(Path::new(&socket), value)).await.ok()??;
            if receipt.is_empty() {
                return None;
            }
            let root = std::env::var_os(if cli == CliKind::Claude { "CLAUDE_CONFIG_DIR" } else { "HOME" })?;
            let (send, ready) = tokio::sync::oneshot::channel();
            std::thread::Builder::new()
                .name("status-receipt".into())
                .spawn(move || {
                    let _ = send.send(status::approved(&peer, cli, Path::new(&root), &receipt));
                })
                .ok()?;
            let command = ready.await.ok()??;
            tail(&command, &bytes).await
        };
        println!("{}", display(&prefix, width, end, extra).await);
    });
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redraw_keeps_the_tightest_quota_when_the_tail_does_not_fit() {
        let now = 1_800_000_000_000;
        let limits = json!({"rate_limits":{"five_hour":{"used_percentage":42.8},"seven_day":{"used_percentage":98.96,"resets_at":now/1000+3600}}});
        let (prefix, report) = status::measure(CliKind::Claude, "studio", limits.to_string().as_bytes(), now, "missing");
        assert!(prefix.starts_with("1% 7d"));
        assert!(prefix.ends_with("1:00"));
        let left = report["readings"][1]["remaining"].as_f64().unwrap();
        assert!((left - 1.04).abs() < 1e-8);
        let text = format!("{prefix} · 工具 🧑\u{200d}🔧\u{061c}\n\u{1b}[2J{}", "wide ".repeat(100));
        for width in [5, 10, 17, 20, 40, 80] {
            let line = status::fit(&prefix, &text, width);
            assert!(line.starts_with(prefix.split_whitespace().next().unwrap()));
            assert_eq!(line.matches('%').count(), 1);
            assert!(!line.ends_with('↻'));
            assert!(!line.chars().any(char::is_control));
            assert!(!line.contains('\u{061c}'));
            assert!(unicode_width::UnicodeWidthStr::width(line.as_str()) <= width);
            if width >= 40 {
                assert!(line.contains("工具 🧑\u{200d}🔧"));
            }
        }
        assert_eq!(status::measure(CliKind::Antigravity, "studio", b"{}", now, "missing").0, "missing");
    }

    #[test]
    #[ignore = "live: the helper's private socket and a fictional custom command"]
    fn one_local_report_carries_no_status_input_or_custom_output() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status");
        runtime.block_on(async {
            const HANG_GUARD: Duration = Duration::from_secs(75);
            tokio::time::timeout(HANG_GUARD, async {
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                let input = br#"{"note":"FICTIONAL_CUSTOM","quota":{"studio":{"remaining_fraction":0.042,"reset_in_seconds":120}}}"#;
                let (prefix, value) = status::measure(CliKind::Antigravity, "studio", input, 1_800_000_000_000, "missing");
                let serve = async {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(!line.contains("FICTIONAL_CUSTOM") && !line.contains("note") && !line.contains("account"));
                    let env: RpcEnvelope = serde_json::from_str(&line).unwrap();
                    let Request::AgentHook { harness: CliKind::Command, report: r } = env.request else { panic!("ordinary hook") };
                    assert_eq!(r["quota_v1"], "antigravity");
                    assert_eq!(r["readings"][0]["reset"], 1_800_000_120_000_i64);
                    let mut answer = serde_json::to_vec(&RpcReply::ok(1, ResponseData::HookAnswer { stdout: Some(String::new()) })).unwrap();
                    answer.push(b'\n');
                    stream.get_mut().write_all(&answer).await.unwrap();
                };
                let ((), reply) = tokio::join!(serve, report(&path, value));
                assert_eq!(reply.unwrap().1, "");
                assert!(prefix.starts_with("4.2%"));
                let expired = Instant::now();
                assert_eq!(display(&prefix, 32, expired, std::future::pending()).await, prefix);
                let good = tail("printf Studio", input).await.unwrap();
                assert!(status::fit(&prefix, &good, 32).ends_with("Studio"));
                assert!(tail("exit 1", input).await.is_none());
                let failed = tail("printf '%05000d' 0", input).await;
                assert!(failed.is_none());
                assert_eq!(status::fit(&prefix, &failed.unwrap_or_default(), 32), prefix);
            })
            .await
            .expect("status command or local socket exceeded the 75 s hang guard");
        });
    }
}

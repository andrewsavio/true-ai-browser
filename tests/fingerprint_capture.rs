#![cfg(windows)]

mod common;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{MockHttp1Server, TempDir, TestPki};
use true_ai_browser::fingerprint::Observation;
use true_ai_browser::{BrowserClient, ClientConfig};

#[tokio::test]
#[ignore = "requires Chrome, Wireshark and permission to capture on the Npcap loopback adapter"]
async fn gate_fingerprint_capture() {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let tshark = PathBuf::from(std::env::var_os("TRUE_AI_TSHARK").expect("set TRUE_AI_TSHARK"));
    let chrome = std::env::var_os("TRUE_AI_CHROME").expect("set TRUE_AI_CHROME");
    let temp = TempDir::new("phase1-tls-audit").unwrap();
    let pcap = temp.path().join("client-hellos.pcapng");
    let profile = temp.path().join("chrome-profile");
    let pki = TestPki::generate().unwrap();
    let browser_origin = MockHttp1Server::spawn_tls(&pki).await;
    let rust_origin = MockHttp1Server::spawn_tls(&pki).await;
    let (browser_port, rust_port) = (browser_origin.addr().port(), rust_origin.addr().port());
    let capture_filter = format!("tcp dst port {browser_port} or tcp dst port {rust_port}");
    let mut capture = Command::new(tshark.with_file_name("dumpcap.exe"))
        .args([
            "-q",
            "-i",
            r"\Device\NPF_Loopback",
            "-f",
            &capture_filter,
            "-a",
            "duration:9",
            "-w",
        ])
        .arg(&pcap)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(4), async {
        while !pcap.is_file() {
            if let Some(status) = capture.try_wait().unwrap() {
                panic!("dumpcap exited before creating a capture: {status}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    if ready.is_err() {
        let _ = capture.kill();
        let output = capture.wait_with_output().unwrap();
        panic!(
            "could not start loopback capture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    let config = ClientConfig {
        tls: pki.tls_config_trusting_test_ca(),
        ..ClientConfig::default()
    };
    let client = BrowserClient::new(config, &[]).unwrap();
    assert_eq!(
        client.get(&rust_origin.base_url()).await.unwrap().body,
        "ok"
    );

    let mut browser = Command::new(chrome)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--headless",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--no-proxy-server",
            "--dump-dom",
        ])
        .arg(browser_origin.base_url())
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let output = tokio::task::spawn_blocking(move || capture.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    if browser.try_wait().unwrap().is_none() {
        browser.kill().unwrap();
        browser.wait().unwrap();
    }
    assert!(
        output.status.success(),
        "dumpcap failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = Command::new(tshark)
        .arg("-r")
        .arg(&pcap)
        .args([
            "-d",
            &format!("tcp.port=={browser_port},tls"),
            "-d",
            &format!("tcp.port=={rust_port},tls"),
            "-Y",
            "tls.handshake.type == 1",
            "-T",
            "fields",
            "-e",
            "tcp.dstport",
            "-e",
            "tls.handshake.ja3",
            "-e",
            "tls.handshake.ja4",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "tshark failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let results = String::from_utf8(output.stdout).unwrap();
    let observe = |port| {
        results
            .lines()
            .find_map(|line| {
                let mut fields = line.split('\t');
                let destination = fields.next()?.parse::<u16>().ok()?;
                let (ja3, ja4) = (fields.next()?, fields.next()?);
                (destination == port && ja3.len() == 32 && ja4.len() == 36).then(|| Observation {
                    ja3: ja3.to_owned(),
                    ja4: ja4.to_owned(),
                })
            })
            .unwrap_or_else(|| panic!("missing observed ClientHello for port {port}: {results}"))
    };
    let rust = observe(rust_port);
    let chrome = observe(browser_port);
    let comparison = rust.compare(&chrome);
    println!("transport: JA3 {} / JA4 {}", rust.ja3, rust.ja4);
    println!("Chrome:    JA3 {} / JA4 {}", chrome.ja3, chrome.ja4);
    println!("comparison: {comparison:?}");
    if let Some(destination) = std::env::var_os("TRUE_AI_AUDIT_PCAP") {
        std::fs::copy(pcap, destination).unwrap();
    }
}

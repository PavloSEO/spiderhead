//! TLS certificate inspection for domain profiling.

use super::*;

/// Runs one command: `(argv, stdin, timeout) -> output`.
pub type RunCommand<'a> = dyn Fn(&[String], &str, f64) -> Option<String> + 'a;

/// Inspect certificate issuer, covered names, protocol, and expiry through the system
/// `openssl` binary.
pub fn tls_with(domain: &str, timeout: f64, run: &RunCommand<'_>) -> Json {
    let argv = |args: &[&str]| args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let session = run(
        &argv(&[
            "s_client",
            "-connect",
            &format!("{domain}:443"),
            "-servername",
            domain,
            "-verify_return_error",
        ]),
        "",
        timeout,
    );
    let Some(session) = session else {
        return json!({"ok": false, "error": "TLS connection failed"});
    };
    let verify_line = session
        .lines()
        .find(|l| l.contains("Verify return code"))
        .unwrap_or("");
    if let Some(code) = verify_line.split(':').next_back() {
        let code = code.trim();
        if !code.is_empty() && !code.starts_with("0") {
            return json!({
                "ok": false,
                "valid": false,
                "error": format!("certificate verification failed: {code}"),
            });
        }
    }
    let protocol = ["Protocol", "Negotiated cipher is"]
        .iter()
        .find_map(|key| {
            session
                .lines()
                .map(str::trim)
                .find(|l| l.contains(*key) && !l.contains("NEGOTIATED"))
                .and_then(|l| l.rsplit([':', ' ']).next())
        })
        .map(|v| {
            if v.starts_with("TLSv") {
                v.to_string()
            } else {
                format!("TLS{v}")
            }
        });
    let details = run(
        &argv(&[
            "x509",
            "-noout",
            "-enddate",
            "-issuer",
            "-ext",
            "subjectAltName",
        ]),
        // `x509` reads the certificate printed by `s_client` from its stdin.
        &session,
        timeout,
    )
    .unwrap_or_else(|| session.clone());
    let get = |prefix: &str| -> Option<String> {
        details
            .lines()
            .find(|l| {
                l.trim_start()
                    .to_lowercase()
                    .starts_with(&prefix.to_lowercase())
            })
            .map(|l| l.split_once('=').map_or("", |(_, v)| v).trim().to_string())
    };
    let not_after = get("notafter").and_then(|v| parse_cert_date(&v));
    let issuer_line = get("issuer").unwrap_or_default();
    let issuer = ["O=", "CN=", "organizationName="]
        .iter()
        .find_map(|key| {
            issuer_line
                .split([',', '/'])
                .find_map(|part| part.trim().strip_prefix(key).map(str::to_string))
        })
        .filter(|s| !s.is_empty());
    // The names follow on the line after the extension header.
    let san: Vec<String> = details
        .split([',', '\n'])
        .filter_map(|part| part.trim().strip_prefix("DNS:").map(str::to_string))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .take(20)
        .collect();
    if issuer.is_none() && san.is_empty() && not_after.is_none() {
        return json!({"ok": false, "error": "the certificate details could not be read"});
    }
    let days_left = not_after.map(|d| d - today_days());
    json!({
        "ok": true,
        "valid": true,
        "protocol": protocol,
        "issuer": issuer,
        "expires": not_after.map(civil_from_days),
        "days_left": days_left,
        "san": san,
    })
}

/// Default TLS probe: system `openssl`; a missing binary degrades to `{"ok": false, ...}`.
pub fn tls(domain: &str, timeout: f64) -> Json {
    if resolve_socket_addresses(domain, 443, &spiderhead_core::host::SystemHost, None).is_err() {
        return json!({"ok": false, "error": "TLS connection failed"});
    }
    tls_with(domain, timeout, &|argv, stdin, timeout| {
        let mut child = std::process::Command::new("openssl")
            .args(argv)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        // Dropped right after the write, so `s_client` sees the end of input.
        if let Some(mut pipe) = child.stdin.take() {
            let _ = std::io::Write::write_all(&mut pipe, stdin.as_bytes());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        let output = rx
            .recv_timeout(std::time::Duration::from_secs_f64(timeout.max(0.1)))
            .ok()?
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        (!text.is_empty()).then_some(text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_details_are_read_from_the_session() {
        let session =
            "Protocol: TLSv1.3\nVerify return code: 0 (ok)\n-----BEGIN CERTIFICATE-----\n";
        let result = tls_with("site.test", 1.0, &|argv, stdin, _| {
            Some(if argv[0] == "s_client" {
                session.to_owned()
            } else {
                assert_eq!(stdin, session);
                "notAfter=Mar  9 07:51:42 2099 GMT\nissuer=C=US, O=Let's Encrypt, CN=YE1\n\
                 X509v3 Subject Alternative Name: \n    DNS:*.site.test, DNS:site.test\n"
                    .to_owned()
            })
        });
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["protocol"], "TLSv1.3");
        assert_eq!(result["issuer"], "Let's Encrypt");
        assert_eq!(result["expires"], "2099-03-09");
        assert_eq!(result["san"], json!(["*.site.test", "site.test"]));
    }
}

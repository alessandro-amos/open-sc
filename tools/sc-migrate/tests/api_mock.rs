//! Fluxo da API contra um servidor HTTP mock local (127.0.0.1): o binário chama o `curl` real, sem
//! nenhuma chamada à API da Anthropic. Confere também que a chave nunca aparece em stdout/stderr.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

const BIN: &str = env!("CARGO_BIN_EXE_sc-migrate");
const KEY: &str = "sk-ant-api03-TESTKEY_mock_1234567890";

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

type Handler = Arc<dyn Fn(&Req, &str) -> (u16, String) + Send + Sync>;

struct Mock {
    base: String,
    reqs: Arc<Mutex<Vec<Req>>>,
}

fn mock(handler: Handler) -> Mock {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let (r2, b2) = (reqs.clone(), base.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut rd = BufReader::new(s.try_clone().unwrap());
            let mut line = String::new();
            if rd.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let mut headers = BTreeMap::new();
            loop {
                let mut h = String::new();
                rd.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            if headers.get("expect").map(|e| e.eq_ignore_ascii_case("100-continue")).unwrap_or(false) {
                s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").unwrap();
            }
            let n: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut body = vec![0u8; n];
            rd.read_exact(&mut body).unwrap();
            let req = Req { method, path, headers, body };
            let (code, resp) = handler(&req, &b2);
            r2.lock().unwrap().push(req);
            let msg = format!("HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            let _ = s.write_all(msg.as_bytes());
        }
    });
    Mock { base, reqs }
}

fn tmpdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("scm-api-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

const LIFTED: &str = r#"// Modulo: "GlassBox/GBLib" | funcoes: 2
// 0x1009200c0 size=0x80 "__ZN2GB14cEcoGameEffectC2EPNS_19cEcoGameDescriptionE"
extern "C" void sc_fn_1009200c0(CpuCtx *ctx) {
    { // 0x1009200ff: mov qword ptr [rbx+0x60], 0
        sc_store64(ctx->rbx + 0x60ull, 0x0ull);
    }
}

// 0x100920140 size=0x40 "__ZN2GB14cEcoGameEffectD2Ev"
extern "C" void sc_fn_100920140(CpuCtx *ctx) {
    { // 0x100920140: ret
        ctx->rsp += 8;
        return;
    }
}
"#;

/// prepare (sem rede) → (dir, jsonl, keyfile)
fn prepared(tag: &str, mode: &str) -> (PathBuf, PathBuf, PathBuf) {
    let d = tmpdir(tag);
    std::fs::write(d.join("GBEcoGameEffect.cpp"), LIFTED).unwrap();
    let jsonl = d.join("batch.jsonl");
    let o = Command::new(BIN)
        .args(["prepare", "--allow-missing-types", "--mode", mode, "--model", "claude-haiku-4-5-20251001", "--recomp-file"])
        .arg(d.join("GBEcoGameEffect.cpp"))
        .arg("--out")
        .arg(&jsonl)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let key = d.join("key.txt");
    std::fs::write(&key, format!("{KEY}\n")).unwrap();
    (d, jsonl, key)
}

fn run(args: &[&str], extra: &[&Path], env_key: bool) -> Output {
    let mut c = Command::new(BIN);
    c.args(args).args(extra);
    c.env_remove("ANTHROPIC_API_KEY");
    if env_key {
        c.env("ANTHROPIC_API_KEY", KEY);
    }
    let o = c.output().unwrap();
    let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(!all.contains(KEY) && !all.contains("TESTKEY"), "chave vazou na saída:\n{all}");
    o
}

fn out(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn message(text: &str) -> Value {
    json!({
        "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-haiku-4-5-20251001",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn", "usage": {"input_tokens": 1200, "output_tokens": 150}
    })
}

fn commands_json(addr: &str) -> String {
    json!({
        "addr": addr,
        "renames": [{"from": "field_60", "to": "mpEcoGame", "scope": "GB::cEcoGameEffect", "evidence": "store em [rbx+0x60]"}],
        "const_names": [], "field_types": [], "local_renames": [], "notes": "ok"
    })
    .to_string()
}

#[test]
fn smoke_test_ok_with_key_file_and_env_key() {
    let (d, jsonl, key) = prepared("smoke", "haiku-commands");
    let m = mock(Arc::new(|r, _| {
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/v1/messages"));
        (200, message(&commands_json("0x1009200c0")).to_string())
    }));
    let o = run(&["smoke-test", "--api-base", &m.base, "--jsonl"], &[&jsonl, Path::new("--key-file"), &key], false);
    let s = out(&o);
    assert!(o.status.success(), "{s}");
    assert!(s.contains("✓ autenticação: HTTP 200"), "{s}");
    assert!(s.contains("✓ modelo aceito: claude-haiku-4-5-20251001"), "{s}");
    assert!(s.contains("✓ resposta obedece ao esquema JSON e parseia 100% (1 renames"), "{s}");
    let reqs = m.reqs.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1, "só a 1ª requisição do JSONL");
    let r = &reqs[0];
    assert_eq!(r.headers.get("x-api-key").map(String::as_str), Some(KEY));
    assert_eq!(r.headers.get("anthropic-version").map(String::as_str), Some("2023-06-01"));
    let body: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["model"], "claude-haiku-4-5-20251001");
    assert!(body.get("custom_id").is_none(), "Messages API recebe só params");
    assert!(body["output_config"]["format"]["schema"].is_object());
    assert!(PathBuf::from(format!("{}.smoke.json", jsonl.display())).exists());

    // Mesma coisa com a chave em ANTHROPIC_API_KEY.
    let o = run(&["smoke-test", "--api-base", &m.base, "--jsonl"], &[&jsonl], true);
    assert!(o.status.success(), "{}", out(&o));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn smoke_test_reports_auth_and_schema_failures() {
    let (d, jsonl, key) = prepared("smokefail", "haiku-commands");
    let m401 = mock(Arc::new(|_, _| (401, json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}).to_string())));
    let o = run(&["smoke-test", "--api-base", &m401.base, "--jsonl"], &[&jsonl, Path::new("--key-file"), &key], false);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("HTTP 401 authentication_error"), "{}", out(&o));

    // Resposta fora do esquema (addr errado + chave extra) e truncada.
    let mbad = mock(Arc::new(|_, _| {
        let mut v: Value = serde_json::from_str(&commands_json("0xdead")).unwrap();
        v["extra"] = json!(1);
        (200, message(&v.to_string()).to_string())
    }));
    let o = run(&["smoke-test", "--api-base", &mbad.base, "--jsonl"], &[&jsonl, Path::new("--key-file"), &key], false);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("✗ esquema"), "{}", out(&o));
    let mtrunc = mock(Arc::new(|_, _| {
        let mut v = message("{\"addr\":");
        v["stop_reason"] = json!("max_tokens");
        (200, v.to_string())
    }));
    let o = run(&["smoke-test", "--api-base", &mtrunc.base, "--jsonl"], &[&jsonl, Path::new("--key-file"), &key], false);
    assert!(out(&o).contains("max_tokens"), "{}", out(&o));

    // Sem chave nenhuma: erro claro, sem rede.
    let o = run(&["smoke-test", "--api-base", &mbad.base, "--jsonl"], &[&jsonl], false);
    assert!(!o.status.success() && out(&o).contains("sem chave"));
    // https obrigatório fora de localhost.
    let o = run(&["smoke-test", "--api-base", "http://example.com", "--jsonl"], &[&jsonl, Path::new("--key-file"), &key], false);
    assert!(!o.status.success() && out(&o).contains("https"));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn batch_submit_status_fetch_roundtrip() {
    let (d, jsonl, key) = prepared("batch", "haiku-commands");
    let results = [
        json!({"custom_id": "hc-1009200c0", "result": {"type": "succeeded", "message": message(&commands_json("0x1009200c0"))}}).to_string(),
        json!({"custom_id": "hc-100920140", "result": {"type": "errored", "error": {"type": "error", "error": {"type": "overloaded_error", "message": "x"}}}}).to_string(),
    ]
    .join("\n")
        + "\n";
    let polls = Arc::new(Mutex::new(0u32));
    let p2 = polls.clone();
    let m = mock(Arc::new(move |r, base| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v1/messages/batches") => {
            let v: Value = serde_json::from_slice(&r.body).unwrap();
            let ids: Vec<&str> = v["requests"].as_array().unwrap().iter().map(|x| x["custom_id"].as_str().unwrap()).collect();
            assert_eq!(ids, ["hc-1009200c0", "hc-100920140"]);
            (200, json!({"id": "msgbatch_test1", "type": "message_batch", "processing_status": "in_progress",
                          "request_counts": {"processing": 2, "succeeded": 0, "errored": 0, "canceled": 0, "expired": 0}}).to_string())
        }
        ("GET", "/v1/messages/batches/msgbatch_test1") => {
            let mut n = p2.lock().unwrap();
            *n += 1;
            if *n == 1 {
                (200, json!({"id": "msgbatch_test1", "processing_status": "in_progress", "request_counts": {"processing": 2}}).to_string())
            } else {
                (200, json!({"id": "msgbatch_test1", "processing_status": "ended", "ended_at": "2026-12-14T00:00:00Z",
                              "request_counts": {"processing": 0, "succeeded": 1, "errored": 1, "canceled": 0, "expired": 0},
                              "results_url": format!("{base}/v1/messages/batches/msgbatch_test1/results")}).to_string())
            }
        }
        ("GET", "/v1/messages/batches/msgbatch_test1/results") => (200, results.clone()),
        other => panic!("rota inesperada {other:?}"),
    }));
    let meta = d.join("batch_meta.json");
    let kf: [&Path; 2] = [Path::new("--key-file"), &key];

    // Portão de custo: sem --confirm/--max-cost-usd não envia; teto baixo aborta.
    let o = run(&["batch-submit", "--api-base", &m.base, "--jsonl"], &[&jsonl, Path::new("--out-meta"), &meta, kf[0], kf[1]], false);
    assert!(!o.status.success() && out(&o).contains("exige --confirm"), "{}", out(&o));
    let o = run(&["batch-submit", "--max-cost-usd", "0.000001", "--confirm", "--api-base", &m.base, "--jsonl"], &[&jsonl, Path::new("--out-meta"), &meta, kf[0], kf[1]], false);
    assert!(!o.status.success() && out(&o).contains("abortado"), "{}", out(&o));
    assert!(m.reqs.lock().unwrap().is_empty(), "nada enviado antes do portão");

    let o = run(&["batch-submit", "--max-cost-usd", "5.0", "--api-base", &m.base, "--jsonl"], &[&jsonl, Path::new("--out-meta"), &meta, kf[0], kf[1]], false);
    assert!(o.status.success(), "{}", out(&o));
    assert!(out(&o).contains("lote criado: msgbatch_test1"));
    let mv: Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    assert_eq!(mv["batch_id"], "msgbatch_test1");
    assert!(!std::fs::read_to_string(&meta).unwrap().contains(KEY));

    let o = run(&["batch-status", "--api-base", &m.base, "--meta"], &[&meta, kf[0], kf[1]], false);
    assert!(o.status.success() && out(&o).contains("processing_status=in_progress"), "{}", out(&o));

    let results_path = d.join("results.jsonl");
    let renames = d.join("renames.toml");
    let cands = d.join("candidates");
    let o = run(
        &["batch-fetch", "--api-base", &m.base, "--meta"],
        &[&meta, Path::new("--out"), &results_path, Path::new("--renames-out"), &renames, Path::new("--candidates-dir"), &cands, kf[0], kf[1]],
        false,
    );
    let s = out(&o);
    assert!(o.status.success(), "{s}");
    assert!(s.contains("2 resultados — 1 válidos, 0 inválidos, 1 errored"), "{s}");
    let toml = std::fs::read_to_string(&renames).unwrap();
    assert!(toml.contains("from = \"field_60\"\nto = \"mpEcoGame\"\nstatus = \"proposed\""), "{toml}");
    assert!(toml.contains("source = \"batch:msgbatch_test1:hc-1009200c0\""), "{toml}");
    let report = std::fs::read_to_string(format!("{}.report.md", results_path.display())).unwrap();
    assert!(report.contains("| sucesso + esquema válido | 1 (50.0%) |"), "{report}");
    // Resultados baixados via results_url com a chave (mesmo host do --api-base).
    let reqs = m.reqs.lock().unwrap().clone();
    let last = reqs.last().unwrap();
    assert_eq!(last.path, "/v1/messages/batches/msgbatch_test1/results");
    assert_eq!(last.headers.get("x-api-key").map(String::as_str), Some(KEY));

    // Reprocessamento offline (--from-file) é idempotente no renames.toml.
    let o = run(&["batch-fetch", "--meta"], &[&meta, Path::new("--out"), &results_path, Path::new("--from-file"), &results_path, Path::new("--renames-out"), &renames, Path::new("--candidates-dir"), &cands], false);
    assert!(o.status.success() && out(&o).contains("0 comandos novos"), "{}", out(&o));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn fetch_migrate_cpp_writes_candidates() {
    let (d, jsonl, _key) = prepared("cpp", "migrate-cpp");
    let code = "#include <cstdint>\nstruct CpuCtx;\nextern \"C\" void sc_fn_1009200c0(CpuCtx *ctx) { (void)ctx; }\n";
    let ok = json!({"addr": "0x1009200c0", "cpp_code": code, "field_names": [{"class": "GB::cEcoGameEffect", "offset": "0x60", "name": "mpEcoGame", "type": "GB::cEcoGame*"}], "const_names": [], "notes": "teste"});
    let bad = json!({"addr": "0x100920140", "cpp_code": "int x;", "field_names": [], "const_names": [], "notes": ""});
    let results = d.join("results.jsonl");
    std::fs::write(
        &results,
        format!(
            "{}\n{}\n",
            json!({"custom_id": "cpp-100920140", "result": {"type": "succeeded", "message": message(&bad.to_string())}}),
            json!({"custom_id": "cpp-1009200c0", "result": {"type": "succeeded", "message": message(&ok.to_string())}})
        ),
    )
    .unwrap();
    let meta = d.join("meta.json");
    std::fs::write(
        &meta,
        json!({"batch_id": "msgbatch_local", "api_base": "https://api.anthropic.com", "api_version": "2023-06-01", "jsonl": jsonl,
               "requests": 2, "estimate": {}, "submitted_at_unix": 0, "processing_status": "ended"})
        .to_string(),
    )
    .unwrap();
    let cands = d.join("candidates");
    let renames = d.join("renames.toml");
    let o = run(&["batch-fetch", "--meta"], &[&meta, Path::new("--out"), &results, Path::new("--from-file"), &results, Path::new("--renames-out"), &renames, Path::new("--candidates-dir"), &cands], false);
    let s = out(&o);
    assert!(o.status.success(), "{s}");
    assert!(s.contains("1 válidos, 1 inválidos"), "{s}");
    let c = std::fs::read_to_string(cands.join("sc_fn_1009200c0.cpp")).unwrap();
    assert!(c.contains("NÃO APROVADO") && c.contains("extern \"C\" void sc_fn_1009200c0"), "{c}");
    assert!(!cands.join("sc_fn_100920140.cpp").exists());
    assert!(std::fs::read_to_string(&renames).unwrap().contains("to = \"mpEcoGame\""));

    // verify-report compila o candidato com -Werror.
    let o = Command::new(BIN).args(["verify-report", "--candidates"]).arg(&cands).args(["-I", "/nonexistent"]).output().unwrap();
    let s = out(&o);
    assert!(o.status.success(), "{s}");
    assert!(s.contains("| compiladas / total | 1 / 1 (100.0%) |"), "{s}");
    let _ = std::fs::remove_dir_all(d);
}

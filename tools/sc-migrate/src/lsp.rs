//! Cliente LSP JSON-RPC mínimo (stdin/stdout, `Content-Length: N\r\n\r\n<json>`) para o clangd.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
}

pub struct Lsp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: i64,
    pub encoding: Encoding,
    /// URIs com publishDiagnostics recebido → nº de diagnósticos de erro.
    pub diagnostics: BTreeMap<String, Vec<Value>>,
    pub timeout: Duration,
}

/// file:// URI (percent-encoding do mínimo necessário).
pub fn path_to_uri(p: &Path) -> String {
    let s = p.to_string_lossy();
    let mut o = String::from("file://");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b'+' | b'@' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn uri_to_path(uri: &str) -> Result<PathBuf> {
    let rest = uri.strip_prefix("file://").ok_or_else(|| anyhow!("URI não-file `{uri}`"))?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = std::str::from_utf8(&bytes[i + 1..i + 3])?;
            out.push(u8::from_str_radix(h, 16)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(PathBuf::from(String::from_utf8(out)?))
}

fn read_message<R: BufRead>(r: &mut R) -> Result<Option<Value>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some(v) = l.strip_prefix("Content-Length:") {
            len = Some(v.trim().parse()?);
        }
    }
    let n = len.ok_or_else(|| anyhow!("mensagem LSP sem Content-Length"))?;
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    Ok(Some(serde_json::from_slice(&buf)?))
}

impl Lsp {
    /// Inicia `clangd` com o diretório do compile_commands.json. Sem índice em disco
    /// (`--background-index=false`): o índice dinâmico dos arquivos abertos basta, e nada é escrito
    /// no repositório (`.cache/clangd`).
    pub fn start(clangd: &Path, compile_commands_dir: &Path, root: &Path, log: Option<&Path>) -> Result<Lsp> {
        let mut cmd = Command::new(clangd);
        cmd.arg(format!("--compile-commands-dir={}", compile_commands_dir.display()))
            .arg("--background-index=false")
            .arg("--rename-file-limit=0")
            .arg("--pch-storage=memory")
            .arg("--log=error")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        match log {
            Some(p) => {
                cmd.stderr(std::fs::File::create(p)?);
            }
            None => {
                cmd.stderr(Stdio::null());
            }
        }
        let mut child = cmd.spawn().with_context(|| format!("iniciando {}", clangd.display()))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            while let Ok(Some(v)) = read_message(&mut r) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let mut lsp = Lsp { child, stdin, rx, next_id: 1, encoding: Encoding::Utf16, diagnostics: BTreeMap::new(), timeout: Duration::from_secs(120) };
        let caps = json!({
            "general": {"positionEncodings": ["utf-8", "utf-16"]},
            "window": {"workDoneProgress": false},
            "workspace": {"workspaceEdit": {"documentChanges": false}, "configuration": false},
            "textDocument": {
                "synchronization": {"didSave": false},
                "rename": {"prepareSupport": true},
                "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                "hover": {"contentFormat": ["plaintext", "markdown"]},
                "publishDiagnostics": {}
            }
        });
        let res = lsp.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": path_to_uri(root),
                "capabilities": caps,
                "offsetEncoding": ["utf-8", "utf-16"],
                "initializationOptions": {"compilationDatabasePath": compile_commands_dir.to_string_lossy()}
            }),
        )?;
        let enc = res
            .pointer("/capabilities/positionEncoding")
            .or_else(|| res.get("offsetEncoding"))
            .and_then(Value::as_str)
            .unwrap_or("utf-16");
        lsp.encoding = if enc == "utf-8" { Encoding::Utf8 } else { Encoding::Utf16 };
        lsp.notify("initialized", json!({}))?;
        Ok(lsp)
    }

    fn send(&mut self, v: &Value) -> Result<()> {
        let body = serde_json::to_vec(v)?;
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len())?;
        self.stdin.write_all(&body)?;
        self.stdin.flush()?;
        Ok(())
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Trata mensagem do servidor que não é a resposta esperada.
    fn handle_incoming(&mut self, v: Value) -> Result<()> {
        let method = v.get("method").and_then(Value::as_str).map(str::to_string);
        match (method.as_deref(), v.get("id")) {
            (Some("textDocument/publishDiagnostics"), None) => {
                let uri = v.pointer("/params/uri").and_then(Value::as_str).unwrap_or_default().to_string();
                let d = v.pointer("/params/diagnostics").and_then(Value::as_array).cloned().unwrap_or_default();
                self.diagnostics.insert(uri, d);
            }
            (Some(m), Some(id)) => {
                // Requisição servidor → cliente: responde neutro.
                let result = match m {
                    "workspace/configuration" => {
                        let n = v.pointer("/params/items").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
                        Value::Array(vec![Value::Null; n])
                    }
                    _ => Value::Null,
                };
                let id = id.clone();
                self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn recv(&mut self, deadline: Instant) -> Result<Value> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.rx.recv_timeout(left) {
            Ok(v) => Ok(v),
            Err(RecvTimeoutError::Timeout) => bail!("timeout esperando o clangd"),
            Err(RecvTimeoutError::Disconnected) => bail!("clangd encerrou a conexão"),
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let v = self.recv(deadline).with_context(|| format!("aguardando resposta de {method}"))?;
            if v.get("method").is_none() && v.get("id").and_then(Value::as_i64) == Some(id) {
                if let Some(e) = v.get("error") {
                    bail!("{method}: erro LSP {}", e);
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            self.handle_incoming(v)?;
        }
    }

    pub fn did_open(&mut self, path: &Path, text: &str) -> Result<String> {
        let uri = path_to_uri(path);
        let lang = match path.extension().and_then(|e| e.to_str()) {
            Some("c") => "c",
            Some("m") => "objective-c",
            Some("mm") => "objective-cpp",
            _ => "cpp",
        };
        self.notify("textDocument/didOpen", json!({"textDocument": {"uri": uri, "languageId": lang, "version": 1, "text": text}}))?;
        Ok(uri)
    }

    /// Espera publishDiagnostics de todos os URIs (AST montada e índice dinâmico atualizado).
    pub fn wait_diagnostics(&mut self, uris: &BTreeSet<String>) -> Result<()> {
        let deadline = Instant::now() + self.timeout;
        while !uris.iter().all(|u| self.diagnostics.contains_key(u)) {
            let v = self.recv(deadline).context("aguardando diagnósticos (indexação) do clangd")?;
            self.handle_incoming(v)?;
        }
        Ok(())
    }

    pub fn shutdown(mut self) -> Result<()> {
        let _ = self.request("shutdown", Value::Null);
        let _ = self.notify("exit", Value::Null);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }
}

/// Posição LSP (linha, caractere na codificação negociada) → offset em bytes no texto.
pub fn pos_to_offset(text: &str, line: u64, character: u64, enc: Encoding) -> Result<usize> {
    let mut off = 0usize;
    let mut cur = 0u64;
    let bytes = text.as_bytes();
    while cur < line {
        match text[off..].find('\n') {
            Some(i) => {
                off += i + 1;
                cur += 1;
            }
            None => bail!("linha {line} além do fim do arquivo"),
        }
    }
    let line_end = text[off..].find('\n').map(|i| off + i).unwrap_or(text.len());
    let line_txt = &text[off..line_end];
    match enc {
        Encoding::Utf8 => {
            let c = character as usize;
            if c > line_txt.len() || !line_txt.is_char_boundary(c) {
                bail!("coluna {character} inválida na linha {line}");
            }
            Ok(off + c)
        }
        Encoding::Utf16 => {
            let mut units = 0u64;
            for (i, ch) in line_txt.char_indices() {
                if units >= character {
                    return Ok(off + i);
                }
                units += ch.len_utf16() as u64;
            }
            if units >= character {
                Ok(line_end)
            } else {
                let _ = bytes;
                bail!("coluna {character} (utf-16) além do fim da linha {line}")
            }
        }
    }
}

/// Offset em bytes → posição LSP.
pub fn offset_to_pos(text: &str, offset: usize, enc: Encoding) -> (u64, u64) {
    let before = &text[..offset];
    let line = before.matches('\n').count() as u64;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let seg = &text[line_start..offset];
    let ch = match enc {
        Encoding::Utf8 => seg.len() as u64,
        Encoding::Utf16 => seg.chars().map(|c| c.len_utf16() as u64).sum(),
    };
    (line, ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_roundtrip_utf16_and_utf8() {
        let t = "ab\n// ção 𝄞 x\nfield_60;\n";
        for enc in [Encoding::Utf8, Encoding::Utf16] {
            let off = t.find('x').unwrap();
            let (l, c) = offset_to_pos(t, off, enc);
            assert_eq!(l, 1);
            assert_eq!(pos_to_offset(t, l, c, enc).unwrap(), off);
        }
        // "// ção 𝄞 " = 3 + 3 (ç,ã,o) + 1 + 2 (surrogate) + 1 = 10 unidades utf-16
        assert_eq!(offset_to_pos(t, t.find('x').unwrap(), Encoding::Utf16), (1, 10));
    }

    #[test]
    fn uri_roundtrip() {
        let p = Path::new("/tmp/a b/ção.h");
        let u = path_to_uri(p);
        assert!(u.starts_with("file:///tmp/a%20b/"));
        assert_eq!(uri_to_path(&u).unwrap(), p);
    }

    #[test]
    fn reads_framed_message() {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
        let raw = format!("Content-Length: {}\r\nContent-Type: application/vscode-jsonrpc\r\n\r\n{body}", body.len());
        let mut r = BufReader::new(raw.as_bytes());
        let v = read_message(&mut r).unwrap().unwrap();
        assert_eq!(v["id"], 1);
        assert!(read_message(&mut r).unwrap().is_none());
    }
}

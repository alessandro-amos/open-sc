//! Cliente HTTP mínimo da Anthropic API via `curl` (subprocesso).
//!
//! Segurança da chave: a chave nunca vai para argv (visível em `ps`), stdout/stderr, logs ou
//! mensagens de erro. Ela é passada ao curl pela configuração em stdin (`--config -`), e o tipo
//! `Secret` não implementa `Display` e tem `Debug` redigido. A chave só é enviada ao host de
//! `--api-base` (https, ou http em 127.0.0.1/localhost para testes com servidor mock).

use anyhow::{anyhow, bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_API_BASE: &str = "https://api.anthropic.com";
pub const DEFAULT_API_VERSION: &str = "2023-06-01";

pub struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redigido>)")
    }
}

impl Secret {
    /// Valida o formato sem nunca exibir o conteúdo.
    pub fn new(raw: &str) -> Result<Secret> {
        let k = raw.trim();
        if k.is_empty() {
            bail!("chave da API vazia");
        }
        if !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("chave da API com caracteres fora de [A-Za-z0-9_-] (conteúdo não exibido)");
        }
        Ok(Secret(k.to_string()))
    }
}

/// Chave de `--key-file` (se dado) ou de `ANTHROPIC_API_KEY`.
pub fn load_key(key_file: Option<&Path>) -> Result<Secret> {
    if let Some(p) = key_file {
        let raw = std::fs::read_to_string(p).map_err(|e| anyhow!("não consegui ler o arquivo de chave {}: {}", p.display(), e.kind()))?;
        return Secret::new(&raw).with_context(|| format!("arquivo de chave {}", p.display()));
    }
    match std::env::var("ANTHROPIC_API_KEY") {
        Ok(v) if !v.trim().is_empty() => Secret::new(&v).context("ANTHROPIC_API_KEY"),
        _ => bail!("sem chave: defina ANTHROPIC_API_KEY ou passe --key-file <arquivo>"),
    }
}

pub struct Client {
    pub base: String,
    pub version: String,
    pub curl: PathBuf,
    pub timeout_s: u64,
    key: Secret,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body).map_err(|e| anyhow!("resposta HTTP {} não é JSON: {e}", self.status))
    }
    pub fn body_snippet(&self) -> String {
        let s = String::from_utf8_lossy(&self.body);
        s.chars().take(2000).collect()
    }
}

fn host_of(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    Some((scheme, host))
}

fn tmp_path(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    std::env::temp_dir().join(format!("sc-migrate-{}-{nanos}-{n}-{tag}", std::process::id()))
}

impl Client {
    pub fn new(base: &str, version: &str, key: Secret) -> Result<Client> {
        let base = base.trim_end_matches('/').to_string();
        let (scheme, host) = host_of(&base).ok_or_else(|| anyhow!("--api-base inválido `{base}`"))?;
        let hostname = host.split(':').next().unwrap_or(host);
        let local = hostname == "127.0.0.1" || hostname == "localhost";
        if !(scheme == "https" || (scheme == "http" && local)) {
            bail!("--api-base precisa ser https (http só em 127.0.0.1/localhost para mocks)");
        }
        let curl = std::env::var_os("SC_MIGRATE_CURL").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("curl"));
        Ok(Client { base, version: version.to_string(), curl, timeout_s: 600, key })
    }

    fn url(&self, path_or_url: &str) -> Result<String> {
        if path_or_url.contains("://") {
            // URL absoluta (results_url): só seguimos para o mesmo esquema+host do --api-base.
            if host_of(path_or_url) != host_of(&self.base) {
                bail!("URL `{path_or_url}` fora do host de --api-base; recusando enviar a chave");
            }
            Ok(path_or_url.to_string())
        } else {
            Ok(format!("{}{}", self.base, path_or_url))
        }
    }

    fn run(&self, method: &str, url: &str, body: Option<&[u8]>, out: &Path) -> Result<u16> {
        let mut cmd = Command::new(&self.curl);
        cmd.arg("-sS").arg("-X").arg(method).arg(url);
        cmd.arg("--config").arg("-");
        cmd.arg("-H").arg(format!("anthropic-version: {}", self.version));
        cmd.arg("-H").arg("accept: application/json");
        cmd.arg("--max-time").arg(self.timeout_s.to_string());
        cmd.arg("-o").arg(out);
        cmd.arg("-w").arg("%{http_code}");
        let body_path = match body {
            Some(b) => {
                let p = tmp_path("body.json");
                std::fs::write(&p, b).with_context(|| format!("gravando {}", p.display()))?;
                cmd.arg("-H").arg("content-type: application/json");
                cmd.arg("--data-binary").arg(format!("@{}", p.display()));
                Some(p)
            }
            None => None,
        };
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().with_context(|| format!("executando {}", self.curl.display()))?;
        {
            let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("sem stdin do curl"))?;
            // A chave só existe aqui, no pipe para o curl.
            stdin.write_all(format!("header = \"x-api-key: {}\"\n", self.key.0).as_bytes())?;
        }
        let o = child.wait_with_output()?;
        if let Some(p) = body_path {
            let _ = std::fs::remove_file(p);
        }
        let code_txt = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr).replace(&self.key.0, "<redigido>");
            bail!("curl falhou ({}): {}", o.status, err.trim());
        }
        code_txt.parse::<u16>().map_err(|_| anyhow!("curl não devolveu código HTTP (`{code_txt}`)"))
    }

    pub fn request(&self, method: &str, path_or_url: &str, body: Option<&[u8]>) -> Result<Response> {
        let url = self.url(path_or_url)?;
        let out = tmp_path("resp");
        let status = self.run(method, &url, body, &out);
        let bytes = std::fs::read(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        Ok(Response { status: status?, body: bytes })
    }

    /// GET direto para arquivo (resultados grandes).
    pub fn download(&self, path_or_url: &str, out: &Path) -> Result<u16> {
        let url = self.url(path_or_url)?;
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d)?;
        }
        self.run("GET", &url, None, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_never_formats() {
        let s = Secret::new("sk-ant-test_123").unwrap();
        assert_eq!(format!("{s:?}"), "Secret(<redigido>)");
        assert!(Secret::new("bad key\"").is_err());
        let e = Secret::new("abc\"def").unwrap_err().to_string();
        assert!(!e.contains("abc"));
    }

    #[test]
    fn base_and_url_guards() {
        let k = || Secret::new("k").unwrap();
        assert!(Client::new("http://example.com", "v", k()).is_err());
        assert!(Client::new("http://127.0.0.1:9", "v", k()).is_ok());
        let c = Client::new("https://api.anthropic.com/", "v", k()).unwrap();
        assert_eq!(c.url("/v1/messages").unwrap(), "https://api.anthropic.com/v1/messages");
        assert!(c.url("https://api.anthropic.com/v1/messages/batches/x/results").is_ok());
        assert!(c.url("https://evil.example/x").is_err());
    }
}

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand};
use sc_migrate::schema::Mode;
use sc_migrate::{api, apply, batch, bulk, prepare, verify};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "sc-migrate", version, about = "Fase 5: Batch API (Anthropic) + clangd LSP + funil de verificação")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct ApiOpts {
    /// Arquivo com a chave (senão usa ANTHROPIC_API_KEY). A chave nunca é impressa.
    #[arg(long)]
    key_file: Option<PathBuf>,
    /// Base da API (https; http só em 127.0.0.1/localhost para mocks).
    #[arg(long, default_value = api::DEFAULT_API_BASE)]
    api_base: String,
    /// Cabeçalho anthropic-version.
    #[arg(long, default_value = api::DEFAULT_API_VERSION)]
    api_version: String,
}

impl ApiOpts {
    fn client(&self) -> Result<api::Client> {
        let key = api::load_key(self.key_file.as_deref())?;
        api::Client::new(&self.api_base, &self.api_version, key)
    }
}

#[derive(Args, Clone)]
struct PriceOpts {
    /// Sobrescreve preço de entrada (USD por 1M tokens, preço padrão; batch = 50%).
    #[arg(long, requires = "price_output")]
    price_input: Option<f64>,
    /// Sobrescreve preço de saída (USD por 1M tokens, preço padrão).
    #[arg(long, requires = "price_input")]
    price_output: Option<f64>,
}

impl PriceOpts {
    fn get(&self) -> Option<(f64, f64)> {
        self.price_input.zip(self.price_output)
    }
}

fn parse_addr(s: &str) -> Result<u64, String> {
    let t = s.trim().trim_start_matches("sc_fn_");
    let h = t.strip_prefix("0x").unwrap_or(t);
    u64::from_str_radix(h, 16).map_err(|e| format!("endereço inválido `{s}`: {e}"))
}

#[derive(Subcommand)]
enum Cmd {
    /// Extrai funções do .cpp levantado e gera o JSONL da Message Batches API + estimativa de custo.
    Prepare {
        /// classes.json do Passo 5.1 (sc-analyze types).
        #[arg(long)]
        types: Option<PathBuf>,
        /// Permite rodar sem classes.json (prompts sem layout factual).
        #[arg(long)]
        allow_missing_types: bool,
        /// vcall_annotations.json do Passo 5.1.
        #[arg(long)]
        annotations: Option<PathBuf>,
        /// Diretório dos headers .h gerados pelo Passo 5.1.
        #[arg(long)]
        headers: Option<PathBuf>,
        /// Arquivo levantado (repetível).
        #[arg(long)]
        recomp_file: Vec<PathBuf>,
        /// Diretório varrido recursivamente por *.cpp levantados (repetível; ordem por caminho + endereço).
        #[arg(long)]
        recomp_dir: Vec<PathBuf>,
        #[arg(long, value_enum, required_unless_present = "retry_from_verify")]
        mode: Option<Mode>,
        /// Id do modelo (claude-haiku-5-5, claude-sonnet-5-5, claude-opus-5-5, ...). Padrão por modo:
        /// haiku-commands → claude-haiku-5-5, migrate-cpp → claude-sonnet-5-5.
        /// Na Rodada 2 (--retry-from-verify), padrão = o modelo do JSONL anterior.
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        out: PathBuf,
        /// Só funções cujo nome demangled começa com `<NS>::` (repetível: GB, SC, SP).
        #[arg(long = "namespace")]
        namespaces: Vec<String>,
        /// Pula eastl::/std::/rw::, inicializadores globais, thunks, funções de 1 instrução e destrutores ≤ 16 B.
        #[arg(long)]
        skip_trivial: bool,
        /// Só métodos de classe (pula funções livres).
        #[arg(long)]
        methods_only: bool,
        /// Não reenvia funções já presentes neste JSONL de lote (repetível).
        #[arg(long)]
        exclude_jsonl: Vec<PathBuf>,
        /// Envia a listagem x86 (comentários do levantado) em vez do C++ levantado (~5–10× menos tokens).
        #[arg(long)]
        asm_only: bool,
        /// Tamanho mínimo de máquina (bytes).
        #[arg(long, default_value_t = 0)]
        min_size: u64,
        /// Tamanho máximo de máquina (bytes; 0 = sem teto).
        #[arg(long, default_value_t = 0)]
        max_size: u64,
        /// Teto de requisições no total (após filtros).
        #[arg(long)]
        max_requests: Option<usize>,
        /// Divide em <out>_partNN.jsonl acima de N requisições por lote.
        #[arg(long, default_value_t = prepare::DEFAULT_SPLIT_REQUESTS)]
        split_requests: usize,
        /// Divide em <out>_partNN.jsonl acima de N bytes por lote.
        #[arg(long, default_value_t = prepare::DEFAULT_SPLIT_BYTES)]
        split_bytes: usize,
        /// Rodada 2: verify.json do verify-report; reenvia só as funções que não compilaram, com o diagnóstico.
        #[arg(long, requires = "prev_jsonl")]
        retry_from_verify: Option<PathBuf>,
        /// JSONL da Rodada 1 (prompts originais).
        #[arg(long)]
        prev_jsonl: Option<PathBuf>,
        /// Diretório dos candidatos da Rodada 1 (padrão: o gravado no verify.json).
        #[arg(long)]
        retry_candidates: Option<PathBuf>,
        /// max_tokens por requisição (padrão: 4096 haiku-commands, 16000 migrate-cpp).
        #[arg(long)]
        max_tokens: Option<u32>,
        /// output_config.effort (low|medium|high|xhigh|max), só em modelos que aceitam.
        #[arg(long)]
        effort: Option<String>,
        /// Não envia output_config.format (structured outputs); a validação local continua.
        #[arg(long)]
        no_structured: bool,
        /// Só estas funções (repetível; hex com ou sem 0x / sc_fn_).
        #[arg(long, value_parser = parse_addr)]
        only: Vec<u64>,
        /// Só as N primeiras funções (ordem de endereço).
        #[arg(long)]
        limit: Option<usize>,
        /// Contagem exata de entrada via /v1/messages/count_tokens (gratuito; precisa de chave).
        #[arg(long)]
        count_tokens: bool,
        #[command(flatten)]
        api: ApiOpts,
        #[command(flatten)]
        price: PriceOpts,
    },
    /// Envia SÓ a 1ª requisição do JSONL à Messages API e confere chave, modelo e esquema.
    SmokeTest {
        #[arg(long)]
        jsonl: PathBuf,
        /// Onde salvar a resposta bruta (padrão: <jsonl>.smoke.json).
        #[arg(long)]
        save_response: Option<PathBuf>,
        #[command(flatten)]
        api: ApiOpts,
    },
    /// Cria o lote (POST /v1/messages/batches) com portão de custo.
    BatchSubmit {
        #[arg(long)]
        jsonl: PathBuf,
        #[arg(long)]
        out_meta: PathBuf,
        /// Confirma o envio (obrigatório sem --max-cost-usd).
        #[arg(long)]
        confirm: bool,
        /// Aborta se o teto estimado (entrada + Σ max_tokens, preço batch) passar deste valor.
        #[arg(long)]
        max_cost_usd: Option<f64>,
        /// Só valida e mostra a estimativa/portão, sem enviar.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        api: ApiOpts,
        #[command(flatten)]
        price: PriceOpts,
    },
    /// Consulta processing_status + request_counts do lote.
    BatchStatus {
        #[arg(long)]
        meta: PathBuf,
        #[command(flatten)]
        api: ApiOpts,
    },
    /// Baixa results_url quando `ended`, valida cada resposta e gera relatório + renames.toml / candidatos .cpp.
    BatchFetch {
        #[arg(long)]
        meta: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Reprocessa um results.jsonl já baixado (sem rede).
        #[arg(long)]
        from_file: Option<PathBuf>,
        /// Espera o lote terminar (consulta a cada --poll-secs).
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value_t = 60)]
        poll_secs: u64,
        /// Destino dos comandos propostos (acrescenta, preservando o arquivo).
        #[arg(long, default_value = "metadata/renames.toml")]
        renames_out: PathBuf,
        #[arg(long, default_value = "out/phase5/candidates")]
        candidates_dir: PathBuf,
        /// Relatório Markdown (padrão: <out>.report.md; JSON ao lado).
        #[arg(long)]
        report: Option<PathBuf>,
        #[command(flatten)]
        api: ApiOpts,
    },
    /// Aplica metadata/renames.toml via clangd (LSP): rename, const_name, field_type, local_rename.
    ApplyRenames {
        #[arg(long)]
        renames: PathBuf,
        /// Diretório com compile_commands.json.
        #[arg(long)]
        compile_commands: PathBuf,
        #[arg(long, default_value = "/usr/bin/clangd")]
        clangd: PathBuf,
        /// Árvores extras de headers/fontes candidatos (p.ex. out/phase5/headers). Repetível.
        #[arg(long)]
        headers: Vec<PathBuf>,
        /// rootUri do LSP (padrão: diretório do compile_commands.json).
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        /// Aplica também entradas `status = "proposed"`.
        #[arg(long)]
        include_proposed: bool,
        /// Prossegue mesmo com erros de compilação nos arquivos abertos.
        #[arg(long)]
        allow_errors: bool,
        /// Aceita field_type cujo tamanho não dá para conferir sem compilar.
        #[arg(long)]
        force_field_types: bool,
        /// Log (stderr) do clangd.
        #[arg(long)]
        clangd_log: Option<PathBuf>,
        /// Não roda a verificação pós-aplicação (clangd novo; rollback se surgir erro).
        #[arg(long)]
        no_verify: bool,
        /// Só comandos destas classes (repetível).
        #[arg(long = "class")]
        classes: Vec<String>,
    },
    /// Agrega votos de vários lotes haiku-commands num renames.toml unificado (promoção mecânica a approved).
    AggregateRenames {
        /// meta.json de cada lote (repetível; pareado por ordem com --results).
        #[arg(long, required = true)]
        meta: Vec<PathBuf>,
        /// results.jsonl de cada lote (repetível; mesma ordem de --meta).
        #[arg(long, required = true)]
        results: Vec<PathBuf>,
        /// Headers do Passo 5.1 (membros conferidos aqui).
        #[arg(long, default_value = "out/phase5/headers")]
        headers: PathBuf,
        #[arg(long, default_value = "metadata/renames.toml")]
        out: PathBuf,
        #[arg(long, default_value_t = 2)]
        min_votes: u32,
        /// Fração mínima dos votos do membro para o destino mais votado (0..1).
        #[arg(long, default_value_t = 2.0 / 3.0)]
        min_share: f64,
        /// Resumo JSON.
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// Aplicador determinístico de renames aprovados sobre uma cópia dos headers do Passo 5.1.
    ApplyHeaderRenames {
        #[arg(long, default_value = "metadata/renames.toml")]
        renames: PathBuf,
        /// Árvore de origem (copiada para --out antes de aplicar; igual a --out = in-place).
        #[arg(long, default_value = "out/phase5/headers")]
        headers: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        include_proposed: bool,
        /// Classe qualificada a não tocar (repetível; p.ex. já renomeada via clangd).
        #[arg(long = "skip-class")]
        skip_classes: Vec<String>,
        /// Só estas classes (repetível).
        #[arg(long = "only-class")]
        only_classes: Vec<String>,
        /// Pula (conta) renames de classes sem header em vez de abortar.
        #[arg(long)]
        skip_missing_class: bool,
        /// Pula (conta) renames de membros ausentes do header (campo não posicionado) em vez de abortar.
        #[arg(long)]
        skip_missing_member: bool,
    },
    /// Compila candidatos em paralelo e gera a tabela de métricas do funil.
    VerifyReport {
        #[arg(long, default_value = "out/phase5/candidates")]
        candidates: PathBuf,
        #[arg(long, default_value = "clang++")]
        cxx: PathBuf,
        /// Diretórios de include (padrão: runtime/include e src/manual se existirem). Repetível.
        #[arg(long = "include", short = 'I')]
        includes: Vec<PathBuf>,
        /// Flag extra do compilador (repetível).
        #[arg(long = "extra-flag", allow_hyphen_values = true)]
        extra_flags: Vec<String>,
        #[arg(long, short = 'j')]
        jobs: Option<usize>,
        /// Resultado do harness diferencial (sc_diff_fn): JSON/JSONL com addr + pass.
        #[arg(long)]
        diff_results: Option<PathBuf>,
        /// Resultado do gate de 1.000 ticks: JSON/JSONL com addr + pass.
        #[arg(long)]
        ticks_results: Option<PathBuf>,
        #[arg(long)]
        out_md: Option<PathBuf>,
        #[arg(long)]
        out_json: Option<PathBuf>,
        /// Sai com código 1 se algum candidato não compilar.
        #[arg(long)]
        require_all: bool,
    },
}

fn run() -> Result<i32> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Prepare {
            types,
            allow_missing_types,
            annotations,
            headers,
            recomp_file,
            recomp_dir,
            mode,
            model,
            out,
            namespaces,
            skip_trivial,
            methods_only,
            asm_only,
            exclude_jsonl,
            min_size,
            max_size,
            max_requests,
            split_requests,
            split_bytes,
            retry_from_verify,
            prev_jsonl,
            retry_candidates,
            max_tokens,
            effort,
            no_structured,
            only,
            limit,
            count_tokens,
            api,
            price,
        } => {
            let (j, est) = if let Some(vj) = retry_from_verify {
                prepare::retry(&prepare::RetryArgs {
                    verify_json: vj,
                    prev_jsonl: prev_jsonl.expect("clap: requires"),
                    candidates: retry_candidates,
                    out,
                    model,
                    max_tokens,
                    price_override: price.get(),
                })?
            } else {
                let mut exclude_addrs = std::collections::BTreeSet::new();
                for j in &exclude_jsonl {
                    exclude_addrs.extend(prepare::jsonl_addrs(j)?);
                }
                let a = prepare::PrepareArgs {
                    types,
                    allow_missing_types,
                    annotations,
                    headers,
                    recomp_files: recomp_file,
                    recomp_dirs: recomp_dir,
                    mode: mode.expect("clap: required"),
                    model: model.unwrap_or_else(|| mode.expect("clap: required").default_model().to_string()),
                    out,
                    max_tokens,
                    effort,
                    no_structured,
                    only,
                    limit,
                    price_override: price.get(),
                    filter: prepare::Filter { namespaces, skip_trivial, min_size, max_size, methods_only, exclude_addrs },
                    asm_only,
                    max_requests,
                    split_requests: split_requests.max(1),
                    split_bytes: split_bytes.max(1024),
                };
                prepare::run(&a)?
            };
            let est = if count_tokens {
                let c = api.client()?;
                let exact = batch::count_tokens(&c, &j)?;
                prepare::estimate_jsonl(&j, price.get(), Some(&exact))?
            } else {
                est
            };
            est.print();
            Ok(0)
        }
        Cmd::SmokeTest { jsonl, save_response, api } => {
            let c = api.client()?;
            let save = save_response.unwrap_or_else(|| {
                let mut s = jsonl.as_os_str().to_owned();
                s.push(".smoke.json");
                PathBuf::from(s)
            });
            let o = batch::smoke_test(&c, &jsonl, Some(&save))?;
            for l in &o.lines {
                println!("{l}");
            }
            println!("{}", if o.ok { "smoke-test OK: pode subir o lote" } else { "smoke-test FALHOU: não suba o lote" });
            Ok(if o.ok { 0 } else { 1 })
        }
        Cmd::BatchSubmit { jsonl, out_meta, confirm, max_cost_usd, dry_run, api, price } => {
            let a = batch::SubmitArgs { jsonl: &jsonl, out_meta: &out_meta, confirm, max_cost_usd, price_override: price.get() };
            if dry_run {
                batch::submit_gate(&a)?;
                println!("dry-run: portão de custo OK; nada enviado");
                return Ok(0);
            }
            let c = api.client()?;
            let m = batch::submit(&c, &a)?;
            println!("lote criado: {} → {}", m.batch_id, out_meta.display());
            batch::print_status(&m);
            Ok(0)
        }
        Cmd::BatchStatus { meta, api } => {
            let c = api.client()?;
            let m = batch::status(&c, &meta)?;
            batch::print_status(&m);
            Ok(0)
        }
        Cmd::BatchFetch { meta, out, from_file, wait, poll_secs, renames_out, candidates_dir, report, api } => {
            let a = batch::FetchArgs { meta, out, from_file, wait, poll_secs, renames_out, candidates_dir, report };
            let client = if a.from_file.is_some() { None } else { Some(api.client()?) };
            batch::fetch(client.as_ref(), &a)?;
            Ok(0)
        }
        Cmd::ApplyRenames { renames, compile_commands, clangd, headers, root, dry_run, include_proposed, allow_errors, force_field_types, clangd_log, no_verify, classes } => {
            let a = apply::ApplyArgs { renames, compile_commands, clangd, headers, root, dry_run, include_proposed, allow_errors, force_field_types, clangd_log, no_verify, classes };
            let r = apply::run(&a)?;
            apply::print_report(&r, a.dry_run);
            Ok(0)
        }
        Cmd::AggregateRenames { meta, results, headers, out, min_votes, min_share, report } => {
            if meta.len() != results.len() {
                bail!("--meta ({}) e --results ({}) precisam vir em pares", meta.len(), results.len());
            }
            let a = bulk::AggregateArgs { batches: meta.into_iter().zip(results).collect(), headers, out, min_votes, min_share, report };
            bulk::aggregate(&a)?;
            Ok(0)
        }
        Cmd::ApplyHeaderRenames { renames, headers, out, include_proposed, skip_classes, only_classes, skip_missing_class, skip_missing_member } => {
            let a = bulk::HeaderApplyArgs {
                renames,
                headers,
                out,
                include_proposed,
                skip_classes: skip_classes.into_iter().collect(),
                only_classes: only_classes.into_iter().collect(),
                skip_missing_class,
                skip_missing_member,
            };
            bulk::apply_headers(&a)?;
            Ok(0)
        }
        Cmd::VerifyReport { candidates, cxx, mut includes, extra_flags, jobs, diff_results, ticks_results, out_md, out_json, require_all } => {
            if includes.is_empty() {
                for d in ["runtime/include", "src/manual"] {
                    if std::path::Path::new(d).is_dir() {
                        includes.push(PathBuf::from(d));
                    }
                }
            }
            let jobs = jobs.unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));
            let a = verify::VerifyArgs { candidates, cxx, includes, extra_flags, jobs, diff_results, ticks_results, out_md, out_json };
            let s = verify::run(&a)?;
            if require_all && s.compiled != s.total {
                bail!("{} de {} candidatos não compilaram", s.total - s.compiled, s.total);
            }
            Ok(0)
        }
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("erro: {e:#}");
            std::process::exit(1);
        }
    }
}

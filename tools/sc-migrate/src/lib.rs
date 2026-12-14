//! sc-migrate — Fase 5 (D1: ferramentas em Rust, sem Python): orquestra a migração incremental do
//! código levantado com a Anthropic Message Batches API, `clangd` (LSP) e um funil de verificação.

pub mod api;
pub mod apply;
pub mod batch;
pub mod bulk;
pub mod extract;
pub mod factual;
pub mod lsp;
pub mod models;
pub mod prepare;
pub mod prompt;
pub mod renames;
pub mod schema;
pub mod verify;

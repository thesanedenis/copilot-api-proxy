//! copilot-api-proxy — Multi-protocol reverse proxy for GitHub Copilot API.

pub mod auth;
pub mod claude;
pub mod config;
pub mod error;
pub mod gemini;
pub mod health_probe;
pub mod initiator;
pub mod llm;
pub mod metrics;
pub mod proxy;
pub mod security;
pub mod server;
pub mod token_counter;

pub use error::Error;

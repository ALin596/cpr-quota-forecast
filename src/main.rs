//! 维护任务与管理页面共享同一实例的预测快照
mod alerts;
mod forecast;
mod history;
mod host;
mod management;
mod monitor;
mod notification;
#[cfg(test)]
mod session_test;
mod settings;
mod snapshot;

use gateway_plugin_sdk::{
    Manifest,
    client::{
        Empty, PluginBuilder, PluginSession, SessionConfig, SessionError, TypedReply, methods,
    },
};
use std::sync::Arc;

const MANIFEST: &[u8] = include_bytes!("../plugin.json");

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let session = PluginSession::accept(
        tokio::io::stdin(),
        tokio::io::stdout(),
        SessionConfig::default(),
    )
    .await?;
    let manifest = Manifest::from_author_slice(MANIFEST)?;
    if session.handshake().plugin_id != manifest.plugin_id()?
        || session.handshake().contributes != manifest.contributes
    {
        return Err(SessionError::Handshake.into());
    }
    let app = plugin(session.handshake().configuration.clone())?;
    session.run(app).await?;
    Ok(())
}

fn plugin(
    configuration: serde_json::Value,
) -> Result<gateway_plugin_sdk::client::ComposedPlugin, gateway_plugin_sdk::client::AuthorError> {
    let cache = Arc::new(snapshot::Forecast::default());
    let worker = cache.clone();
    let configuration = Arc::new(configuration);
    let worker_config = configuration.clone();
    PluginBuilder::from_json(MANIFEST)?
        .on(methods::RECONCILE, move |call| {
            let worker = worker.clone();
            let config = worker_config.clone();
            async move {
                // 同一轮复用账号目录。用量或额度扫描失败时仍检查最新账号状态
                let directory = tokio::sync::OnceCell::new();
                let config = settings::Config::read(&config)?;
                let sync = worker
                    .update(&call.host, snapshot::Mode::Scheduled, &directory, &config)
                    .await;
                monitor::check(&call.host, &config, &worker, &directory).await?;
                sync?;
                Ok(TypedReply::new(Empty {}))
            }
        })?
        .management(management::registration(), move |call| {
            management::handle(Arc::clone(&cache), configuration.clone(), call)
        })?
        .build()
}

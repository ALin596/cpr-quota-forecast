//! 维护任务与管理页面共享同一实例的预测快照
mod history;
mod host;
mod management;
#[cfg(test)]
mod session_test;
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
    session.run(plugin()?).await?;
    Ok(())
}

fn plugin()
-> Result<gateway_plugin_sdk::client::ComposedPlugin, gateway_plugin_sdk::client::AuthorError> {
    let cache = Arc::new(snapshot::Forecast::default());
    let worker = cache.clone();
    PluginBuilder::from_json(MANIFEST)?
        .on(methods::RECONCILE, move |call| {
            let worker = worker.clone();
            async move {
                worker.update(&call.host, snapshot::Mode::Scheduled).await?;
                Ok(TypedReply::new(Empty {}))
            }
        })?
        .management(management::registration(), move |call| {
            management::handle(Arc::clone(&cache), call)
        })?
        .build()
}

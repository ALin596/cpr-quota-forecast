mod history;
mod host;
mod management;
#[cfg(test)]
mod session_test;

use gateway_plugin_sdk::{
    Manifest,
    client::{PluginBuilder, PluginSession, SessionConfig, SessionError},
};
use std::sync::Arc;
use tokio::sync::Mutex;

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
    let cache = Arc::new(Mutex::new(history::Cache::default()));
    PluginBuilder::from_json(MANIFEST)?
        .management(management::registration(), move |call| {
            management::handle(Arc::clone(&cache), call)
        })?
        .build()
}

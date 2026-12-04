//! A signed phone reads one generic phase from the live host projection.
use crate::{bridge, server::App};
use ox_desk_core::host_protocol::{
    Client, LIVE_ACTIVITY_STATUS, LiveActivityStatus, Scope, Server, VERSION, supported,
};
use std::{io, time::Duration};
use tokio::io::BufReader;

pub(crate) async fn read(app: &App, scope: &Scope, thread: &str) -> LiveActivityStatus {
    tokio::time::timeout(Duration::from_secs(4), read_host(app, scope, thread))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(LiveActivityStatus::Unknown)
}

async fn read_host(app: &App, scope: &Scope, thread: &str) -> io::Result<LiveActivityStatus> {
    let host = bridge::connect(&app.host).await?;
    let (reader, mut writer) = host.into_split();
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    let Server::Hello {
        version,
        capabilities,
        projects,
        routes,
        ..
    } = serde_json::from_slice(&bridge::line(&mut reader, &mut buf).await?)?
    else {
        return Ok(LiveActivityStatus::Unknown);
    };
    let access =
        bridge::Access::for_phone(projects.into_iter().collect(), routes.into_iter().collect());
    if !supported(version)
        || !capabilities
            .iter()
            .any(|entry| entry == LIVE_ACTIVITY_STATUS)
        || !access.reachable(app, scope)
    {
        return Ok(LiveActivityStatus::Unknown);
    }
    bridge::write(
        &mut writer,
        &Client::ReadLiveActivity {
            scope: scope.clone(),
            thread: thread.to_owned(),
        },
    )
    .await?;
    for _ in 0..8 {
        match serde_json::from_slice(&bridge::line(&mut reader, &mut buf).await?)? {
            Server::LiveActivity { status } => return Ok(status),
            Server::Error { .. } => break,
            _ => {}
        }
    }
    Ok(LiveActivityStatus::Unknown)
}

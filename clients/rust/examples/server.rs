//! A server creates one client at startup and closes it at shutdown. The install id and the country come from the client app.
//!
//! `ANALYTICS_URL=https://analytics.example.com/<sourceName> ANALYTICS_TOKEN=... cargo run --example server`

use std::time::Duration;

use vapolia_analytics::{Client, Device, Options, Props};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(Options { token: std::env::var("ANALYTICS_TOKEN").ok(), ..Options::new(std::env::var("ANALYTICS_URL")?) })?;

    // What the app reported about the installation, whitelisted per source.
    let session = client.session("11111111-0000-0000-0000-000011111111", Device::new("FR")).with_context([("plan", "free")]);
    session.track("online_create", [("mode", "duel")]);
    session.track("game_end", Props::new().with("result", "win").with("moves", 34));

    // What happened on the server's own side, for no installation. It needs a server token.
    client.server_session().track("season_closed", Props::new());

    client.close(Duration::from_secs(5))?;
    println!("{:?}", client.stats());
    Ok(())
}

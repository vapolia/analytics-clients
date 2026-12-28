//! A desktop app starts one client at launch and stops it before it exits.
//!
//! `ANALYTICS_URL=https://analytics.example.com/<sourceName> cargo run --example desktop --features desktop`

use std::time::Duration;

use vapolia_analytics::{AppOptions, DesktopAnalytics, Options, Props};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let analytics = DesktopAnalytics::start(Options {
        app: AppOptions::new("com.example.myapp"),
        // The build token the CI obtained for this binary, if any.
        token: option_env!("ANALYTICS_BUILD_TOKEN").map(str::to_owned),
        ..Options::new(std::env::var("ANALYTICS_URL")?)
    })?;

    if analytics.is_first_run() {
        analytics.track("first_open", Props::new());
    }
    analytics.track("app_open", Props::new());

    if analytics.consent_answer().is_none() && analytics.requires_prior_consent() {
        println!("The welcome popup asks its question here. Until the answer, nothing is written or sent.");
    }

    analytics.stop(Duration::from_secs(2))?;
    println!("{:?}", analytics.stats());
    Ok(())
}

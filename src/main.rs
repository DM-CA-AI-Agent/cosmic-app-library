// SPDX-License-Identifier: GPL-3.0-only

mod config;
mod groups;
mod localize;
mod settings;
mod source;
mod state;
mod view;

use clap::Parser;
use cosmic_gpui::{CosmicTheme, Instance};
use gpui::{AppContext, QuitMode};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::config::{APP_ID, VERSION};
use crate::view::{AppLibrary, Services};

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
#[command(propagate_version = true)]
struct Args {
    #[clap(subcommand)]
    subcommand: Option<Task>,
}

/// The command line, which doubles as the D-Bus action names.
#[derive(Debug, Serialize, Deserialize, Clone, clap::Subcommand)]
pub enum Task {
    #[clap(about = "Start app-library with an input")]
    Input { input: Option<String> },
    #[clap(about = "Close app-library if open")]
    Close,
    #[clap(about = "Run a standalone instance (not single-instance)")]
    Run,
}

fn main() -> anyhow::Result<()> {
    init_logging();
    let args = Args::parse();
    info!("Cosmic App Library ({APP_ID})");
    info!("Version: {VERSION}");
    localize::localize();

    // D-Bus and app startup run on tokio; the UI runs on GPUI.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let _guard = runtime.enter();

    let standalone = matches!(args.subcommand, Some(Task::Run));
    let mut services = Services {
        session: None,
        activations: None,
        gpus: Vec::new().into(),
    };
    if standalone {
        services.session = runtime.block_on(zbus::Connection::session()).ok();
    } else {
        let action = match &args.subcommand {
            Some(task) => Some(serde_json::to_string(task)?),
            None => None,
        };
        match runtime.block_on(cosmic_gpui::single_instance(APP_ID, action.as_deref()))? {
            Instance::Forwarded => return Ok(()),
            Instance::Primary(connection, activations) => {
                services.session = Some(connection);
                services.activations = Some(activations);
            }
        }
    }
    services.gpus = runtime
        .block_on(async {
            let system = zbus::Connection::system().await.ok()?;
            let gpus = cosmic_launch::gpu::enumerate(&system).await?;
            Some(gpus.collect::<Vec<_>>())
        })
        .unwrap_or_default()
        .into();

    gpui_platform::application()
        .with_assets(source::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            CosmicTheme::init(cx);
            CosmicTheme::follow_changes(cx);
            // Nothing is shown until another launch or a shortcut asks for it.
            // The library keeps itself alive here.
            let library = cx.new(|cx| AppLibrary::new(services, cx));
            if standalone {
                library.update(cx, |library, cx| library.open_standalone(cx));
            }
            cx.set_global(Running(library));
        });
    Ok(())
}

struct Running(#[allow(dead_code)] gpui::Entity<AppLibrary>);

impl gpui::Global for Running {}

fn init_logging() {
    use tracing_subscriber::{EnvFilter, fmt};

    let filter = EnvFilter::try_from_default_env().unwrap_or(if cfg!(debug_assertions) {
        EnvFilter::new(format!("warn,{}=debug", env!("CARGO_CRATE_NAME")))
    } else {
        EnvFilter::new("warn")
    });
    fmt().with_env_filter(filter).with_target(false).init();
}

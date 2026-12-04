use std::{io, time::Duration};

use crossterm::event::{self, Event, KeyEventKind};
use ratatui::Terminal;

pub mod app;
pub mod components;
pub mod content_hash;
pub mod events;
pub mod export;
pub mod headless;
pub mod infra;
mod layout;
pub mod precheck;
mod staging;
mod style;
pub mod update;
pub mod utils;
pub mod validate;

pub async fn run_app<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    update_available: Option<String>,
) -> io::Result<()> {
    let mut app = app::App::new(update_available).await;
    app.health_check_state.run_health_checks();

    loop {
        app.update().await;
        terminal.draw(|f| layout::ui(f, &mut app))?;

        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && app.handle_key_event(key).await?
        {
            return Ok(());
        }
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SILVA_WORKFLOW_HOME: &str = "SILVA_WORKFLOW_HOME";

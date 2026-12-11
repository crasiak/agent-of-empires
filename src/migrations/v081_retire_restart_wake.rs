//! Migration v081: upstream's v067 dropped `[session] restart_wake_message` and
//! `startup_recovery_wake` once its restarts stopped sending a wake message (#6058).
//! The fork keeps the restart wake, so this slot keeps both settings and changes nothing.

use anyhow::Result;

pub fn run() -> Result<()> {
    tracing::info!(target: "migrations.v081", "restart wake settings kept; nothing to change");
    Ok(())
}

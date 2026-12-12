//! Registered `WorkerRecord.launch_executable` and `launch_resolved_executable`, retired alongside
//! v078; spawns rewrite worker records, so no migration drops them.

use anyhow::Result;

pub fn run() -> Result<()> {
    tracing::info!("v072: no data to change");
    Ok(())
}

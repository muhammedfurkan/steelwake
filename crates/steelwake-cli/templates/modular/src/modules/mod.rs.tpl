//! Module registry.
//!
//! The lines between the `steelwake:` markers are maintained by `steelwake make module`; edit anything
//! outside the markers freely. Keep entries sorted; the tool inserts them in sorted order.

use steelwake::prelude::*;

// steelwake:modules:begin
pub mod users;
// steelwake:modules:end

/// Registers every module with the application.
pub fn register_all(app: &mut App) -> Result<()> {
    // steelwake:register:begin
    app.register(users::module())?;
    // steelwake:register:end
    Ok(())
}

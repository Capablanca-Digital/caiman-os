//! caiman-vault: keeps the backups a Caimanos cluster sends it, on a
//! machine of its own, and has no order to delete them.

fn main() -> anyhow::Result<()> {
    caiman_vault::run()
}

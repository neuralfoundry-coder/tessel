//! Lists the names, never the values, of the stored environment variables.

fn main() -> anyhow::Result<()> {
    for (name, value) in protocol::vars::load()? {
        println!("{name} ({} characters)", value.chars().count());
    }
    Ok(())
}

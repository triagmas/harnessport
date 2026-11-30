//! Экспорт JSON-схем контракта: `export_schema <каталог>`.
//!
//! Пишет по файлу на схему в указанный каталог. Никаких секретов и runtime
//! состояния: только типы контракта.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory: PathBuf = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "sdk/schema/v1".to_string())
        .into();
    std::fs::create_dir_all(&directory)?;
    let schemas = harnessport_protocol::schema::schemas();
    for (name, schema) in &schemas {
        let path = directory.join(format!("{name}.json"));
        let mut text = serde_json::to_string_pretty(schema)?;
        text.push('\n');
        std::fs::write(&path, text)?;
        println!("схема: {}", path.display());
    }
    println!("готово: {} схем в {}", schemas.len(), directory.display());
    Ok(())
}

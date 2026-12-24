use std::{env, fmt::Write, fs, path::Path};
fn embed(root: &Path, dir: &Path, prefix: &str, out: &mut String) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.')
            || matches!(
                &*name,
                "tests" | "__tests__" | "node_modules" | "package.json"
            )
            || name.contains(".test.")
            || name.contains(".spec.")
        {
            continue;
        }
        let ty = entry.file_type().unwrap();
        if ty.is_dir() {
            embed(root, &path, prefix, out)
        } else if ty.is_file() {
            let key = format!(
                "{prefix}{}",
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            );
            writeln!(
                out,
                "{key:?} => Some(include_bytes!({:?})),",
                path.canonicalize().unwrap()
            )
            .unwrap();
        }
    }
}
fn main() {
    let mut out = String::from("match path {\n");
    for (dir, prefix) in [("web", ""), ("../../packages/ui", "ui/")] {
        println!("cargo:rerun-if-changed={dir}");
        embed(Path::new(dir), Path::new(dir), prefix, &mut out);
    }
    out.push_str("_=>None}");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("assets.rs"),
        out,
    )
    .unwrap();
}

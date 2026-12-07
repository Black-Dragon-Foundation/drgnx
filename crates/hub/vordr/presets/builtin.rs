//! The built-in presets, embedded: one file each, so adding a language adds a file and a line here.

pub(super) const FILES: &[(&str, &str)] = &[
    ("cargo", include_str!("cargo.toml")),
    ("npm", include_str!("npm.toml")),
    ("pnpm", include_str!("pnpm.toml")),
    ("yarn", include_str!("yarn.toml")),
    ("go", include_str!("go.toml")),
    ("python", include_str!("python.toml")),
    ("gradle", include_str!("gradle.toml")),
    ("maven", include_str!("maven.toml")),
    ("cmake", include_str!("cmake.toml")),
    ("zig", include_str!("zig.toml")),
    ("plain", include_str!("plain.toml")),
    ("files", include_str!("files.toml")),
    ("git", include_str!("git.toml")),
    ("dotnet", include_str!("dotnet.toml")),
];

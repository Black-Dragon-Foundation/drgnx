//! `stig::secret`: the one list of the names of secret files (docs/develop/hub.md, "Private files").
//! test-pattern: a table of names, each with its answer. `eykt`'s snapshot test holds git to the same table's rule.

#[test]
fn every_name_of_the_old_lists_is_a_secret_name() {
    for path in [
        // the search's
        ".env",
        ".env.local",
        "app/.env.prod.local",
        ".local.env",
        "secrets.env",
        "k.pem",
        "keys/k.key",
        "store/s.p12",
        "store/s.pfx",
        "store/s.kdbx",
        "store/s.keystore",
        "store/s.jks",
        "store/s.asc",
        "store/s.gpg",
        "id_rsa",
        "id_dsa",
        "home/id_ed25519",
        "id_ecdsa",
        "id_rsa.old",
        ".ssh/config",
        ".aws/credentials",
        "netrc",
        "_netrc",
        "x.netrc.bak",
        ".authinfo",
        ".authinfo~",
        // the sandbox's
        ".npmrc",
        "etc/npmrc",
        "node/etc/npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pypirc",
        ".netrc",
        ".git-credentials",
        "credentials",
        "a/credentials.toml",
        "credentials.json",
        "auth.json",
        // capital letters
        ".ENV",
        "A/Server.PEM",
    ] {
        assert!(stig::secret::named(path), "{path} is a secret name");
    }
}

#[test]
fn a_word_in_a_name_and_a_public_key_are_not_secret() {
    for path in [
        "id_rsa.pub",
        "id_ed25519-cert.pub",
        "src/secrets.rs",
        "src/secret_key.rs",
        "notes/credentials.md",
        "app/secrets.txt",
        "docs/environment.md",
        "src/env.rs",
        "lib/netrc.py",
        "lisp/authinfo.el",
        "src/netrcparse",
        "etc/npmrc.md",
        "myetc/npmrc",
        "ssh/config",
    ] {
        assert!(!stig::secret::named(path), "{path} is not a secret name");
    }
}
/// The names that stand for a whole file name match a file of that name, not a folder of it and not the source or the
/// example beside it. The key suffixes are taken as they were: a signature (`*.asc`, `*.gpg`) is one of them.
#[test]
fn a_folder_and_a_source_file_of_a_secret_name_stay_open() {
    for path in [
        "src/credentials/mod.rs",
        "credentials/readme.txt",
        "auth.json/schema.ts",
        "src/credentials.rs",
        "auth.json.example",
        "credentials.json.in",
        "keys/id.pub",
    ] {
        assert!(!stig::secret::named(path), "{path} is not a secret name");
    }
    for path in ["dist/drgnx.tar.gz.asc", "dist/drgnx.tar.gz.gpg", "pub.asc"] {
        assert!(stig::secret::named(path), "{path} is taken as a secret");
    }
}

/// The example of an environment file holds no value, and a project's own `auth.json` below a folder is its data. Both
/// are secret where tools keep them: at the top of a project and in a folder whose name begins with a dot.
#[test]
fn an_example_and_a_projects_own_auth_json_are_not_secret() {
    for path in [
        ".env.example",
        "app/.env.sample",
        ".env.template",
        ".ENV.DIST",
        "locales/en/auth.json",
        "app/config/credentials.json",
        "/srv/work/project/locales/auth.json",
        "./locales/auth.json",
    ] {
        assert!(!stig::secret::named(path), "{path} is not a secret name");
    }
    for path in [
        ".env.local.example",
        ".env.examples",
        "auth.json",
        "Credentials.json",
        ".config/composer/auth.json",
        "/srv/work/.codex/auth.json",
    ] {
        assert!(stig::secret::named(path), "{path} is a secret name");
    }
}

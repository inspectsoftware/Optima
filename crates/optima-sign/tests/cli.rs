//! The tool as installer.ps1 runs it, against the vectors the C# tool (tools/Optima.SignUpdate)
//! made with a throwaway key: `vectors/setup.bin.sig` is its signature of `setup.bin` as 1.2.3.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use optima_core::updates::{self, Version};
use sha2::{Digest, Sha256};

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors");

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_optima-sign")).args(args).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn vector(name: &str) -> PathBuf {
    Path::new(VECTORS).join(name)
}

fn sha(path: &Path) -> Vec<u8> {
    Sha256::digest(fs::read(path).unwrap()).to_vec()
}

fn csharp_public_key() -> String {
    fs::read_to_string(vector("csharp-throwaway-key.pub")).unwrap().trim().to_string()
}

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("optima-sign-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_signature_the_csharp_tool_made_verifies_as_the_app_checks_it() {
    let signature = fs::read_to_string(vector("setup.bin.sig")).unwrap();
    let sha = sha(&vector("setup.bin"));

    assert!(updates::verify(&sha, Version::parse("1.2.3").unwrap(), &signature, &csharp_public_key()));
    assert!(!updates::verify(&sha, Version::parse("1.2.4").unwrap(), &signature, &csharp_public_key()));
    // Not by the release key, so the tool's own verify, which checks against that key, says no.
    let o = tool(&["verify", vector("setup.bin").to_str().unwrap(), "1.2.3"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).starts_with("the signature does NOT match the key in this build"));
}

#[test]
fn sign_with_the_csharp_key_writes_a_sig_beside_the_setup() {
    let t = Temp::new("sign");
    let setup = t.0.join("Optima-Setup-0.9.0.exe");
    fs::copy(vector("setup.bin"), &setup).unwrap();

    let o = tool(&["sign", setup.to_str().unwrap(), "0.9", vector("csharp-throwaway-key.pem").to_str().unwrap()]);

    assert_eq!(o.status.code(), Some(0));
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    assert_eq!(stdout(&o), format!("signed Optima-Setup-0.9.0.exe as 0.9.0{nl}"));
    let signature = fs::read_to_string(t.0.join("Optima-Setup-0.9.0.exe.sig")).unwrap();
    assert_eq!(signature.len(), 88, "base64 of r and s, nothing after it");
    assert!(updates::verify(&sha(&setup), Version::new(0, 9, 0), &signature, &csharp_public_key()));
}

#[test]
fn keygen_prints_the_public_key_of_the_file_it_writes_and_never_overwrites_it() {
    let t = Temp::new("keygen");
    let key = t.0.join("nested").join("key.pem");

    let o = tool(&["keygen", key.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    let public = stdout(&o).trim().to_string();
    let written = fs::read(&key).unwrap();
    assert!(written.starts_with(b"-----BEGIN PRIVATE KEY-----\n") && written.ends_with(b"-----END PRIVATE KEY-----"));

    let again = tool(&["keygen", key.to_str().unwrap()]);
    assert_eq!(again.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists. It is not overwritten."));
    assert_eq!(fs::read(&key).unwrap(), written);

    let setup = t.0.join("setup.exe");
    fs::write(&setup, b"setup").unwrap();
    assert_eq!(tool(&["sign", setup.to_str().unwrap(), "1.0.0", key.to_str().unwrap()]).status.code(), Some(0));
    let signature = fs::read_to_string(t.0.join("setup.exe.sig")).unwrap();
    assert!(updates::verify(&sha(&setup), Version::new(1, 0, 0), &signature, &public));
}

#[test]
fn verify_without_a_sig_is_no_and_anything_else_is_the_usage() {
    let t = Temp::new("verify");
    let setup = t.0.join("setup.exe");
    fs::write(&setup, b"setup").unwrap();

    let o = tool(&["verify", setup.to_str().unwrap(), "1.0.0"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).starts_with("the signature does NOT match the key in this build"));

    for args in [&[][..], &["sign", "a", "1.x", "k"], &["verify", "a"], &["keygen"]] {
        let o = tool(args);
        assert_eq!(o.status.code(), Some(64), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).starts_with("usage: keygen <key.pem> | sign"));
    }
}

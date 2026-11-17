//! Release-side half of the update signature (tools/Optima.SignUpdate; the app-side half is
//! optima_core::updates::verify):
//!
//!   optima-sign keygen <private-key.pem>
//!       makes the key pair once. The private key goes to the file, which must stay outside every
//!       repository and be backed up; the public key is printed, and goes into updates::PUBLIC_KEY.
//!       An existing file is never overwritten: a new key means every installed Optima refuses every
//!       later update.
//!
//!   optima-sign sign <Optima-Setup-x.y.z.exe> <x.y.z> <private-key.pem>
//!       writes <setup>.sig beside the setup, which is uploaded to the release with it.
//!
//!   optima-sign verify <Optima-Setup-x.y.z.exe> <x.y.z>
//!       checks a setup and its .sig the way the app will, against the key compiled into this build.
//!
//! Exit code 0 is success; anything else is not. Keys, signatures and output are the C# tool's.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use optima_core::updates::{self, Version};
use p256::SecretKey;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use sha2::{Digest, Sha256};

/// Console.WriteLine's line end.
const NL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprint!("{message}{NL}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<u8, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["keygen", path] => keygen(path),
        ["sign", setup, version, key] => match Version::parse(version) {
            Some(version) => {
                let key = read_key(key)?;
                let signature = sign(&hash(setup)?, version, &key);
                fs::write(format!("{setup}.sig"), signature).map_err(|e| format!("{setup}.sig: {e}"))?;
                let name = Path::new(setup).file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                print!("signed {name} as {}{NL}", version.three());
                Ok(0)
            }
            None => Ok(usage()),
        },
        ["verify", setup, version] => match Version::parse(version) {
            Some(version) => {
                let sig = format!("{setup}.sig");
                let ok = Path::new(&sig).is_file() && updates::verify(&hash(setup)?, version, &read_text(&sig)?, updates::PUBLIC_KEY);
                let verdict = if ok { "matches" } else { "does NOT match" };
                print!("the signature {verdict} the key in this build{NL}");
                Ok(if ok { 0 } else { 1 })
            }
            None => Ok(usage()),
        },
        _ => Ok(usage()),
    }
}

fn usage() -> u8 {
    eprint!("usage: keygen <key.pem> | sign <setup.exe> <version> <key.pem> | verify <setup.exe> <version>{NL}");
    64
}

fn keygen(path: &str) -> Result<u8, String> {
    let path: PathBuf = std::path::absolute(path).map_err(|e| format!("{path}: {e}"))?;
    if path.exists() {
        eprint!("{} already exists. It is not overwritten.{NL}", path.display());
        return Ok(2);
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let key = SecretKey::random(&mut rand_core::OsRng);
    fs::write(&path, pkcs8_pem(&key)?).map_err(|e| format!("{}: {e}", path.display()))?;
    print!("{}{NL}", public_key(&key)?);
    Ok(0)
}

/// What .NET's ExportPkcs8PrivateKeyPem writes: LF line ends and none after the last line.
fn pkcs8_pem(key: &SecretKey) -> Result<String, String> {
    let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(|e| e.to_string())?;
    Ok(pem.trim_end().to_string())
}

/// SubjectPublicKeyInfo, base64: the form updates::PUBLIC_KEY takes.
fn public_key(key: &SecretKey) -> Result<String, String> {
    let der = key.public_key().to_public_key_der().map_err(|e| e.to_string())?;
    Ok(BASE64.encode(der.as_bytes()))
}

/// The private key from a PEM file, as ECDsa.ImportFromPem reads it: PKCS#8 ("PRIVATE KEY") or SEC1
/// ("EC PRIVATE KEY").
fn read_key(path: &str) -> Result<SecretKey, String> {
    let text = read_text(path)?;
    let invalid = |e: &dyn std::fmt::Display| format!("{path}: not a P-256 private key: {e}");
    if let Some(pem) = pem_block(&text, "PRIVATE KEY") {
        SecretKey::from_pkcs8_pem(pem).map_err(|e| invalid(&e))
    } else if let Some(pem) = pem_block(&text, "EC PRIVATE KEY") {
        SecretKey::from_sec1_pem(pem).map_err(|e| invalid(&e))
    } else {
        Err(invalid(&"no PEM private key in it"))
    }
}

fn pem_block<'a>(text: &'a str, label: &str) -> Option<&'a str> {
    let begin = text.find(&format!("-----BEGIN {label}-----"))?;
    let end_marker = format!("-----END {label}-----");
    let end = begin + text[begin..].find(&end_marker)? + end_marker.len();
    Some(&text[begin..end])
}

/// File.ReadAllText: a UTF-8 byte order mark is not part of the text.
fn read_text(path: &str) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text))
}

fn hash(path: &str) -> Result<Vec<u8>, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut sha = Sha256::new();
    std::io::copy(&mut file, &mut sha).map_err(|e| format!("{path}: {e}"))?;
    Ok(sha.finalize().to_vec())
}

/// UpdateSignature.Sign: ECDSA P-256 / SHA-256 over the payload, base64 r‖s.
fn sign(setup_sha256: &[u8], version: Version, key: &SecretKey) -> String {
    let signature: Signature = SigningKey::from(key).sign(&updates::payload(setup_sha256, version));
    BASE64.encode(signature.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors");

    fn vector(name: &str) -> String {
        format!("{VECTORS}/{name}")
    }

    #[test]
    fn a_key_the_csharp_tool_made_is_read_and_written_back_byte_for_byte() {
        let key = read_key(&vector("csharp-throwaway-key.pem")).unwrap();
        assert_eq!(pkcs8_pem(&key).unwrap(), fs::read_to_string(vector("csharp-throwaway-key.pem")).unwrap());
        assert_eq!(public_key(&key).unwrap(), read_text(&vector("csharp-throwaway-key.pub")).unwrap().trim());
    }

    #[test]
    fn a_rust_signature_with_the_csharp_key_verifies_as_the_app_checks_it() {
        let key = read_key(&vector("csharp-throwaway-key.pem")).unwrap();
        let public = read_text(&vector("csharp-throwaway-key.pub")).unwrap();
        let sha = hash(&vector("setup.bin")).unwrap();
        let v = Version::parse("1.2.3").unwrap();

        let signature = sign(&sha, v, &key);

        assert!(updates::verify(&sha, v, &signature, public.trim()));
        assert!(!updates::verify(&sha, Version::parse("1.2.4").unwrap(), &signature, public.trim()));
    }

    #[test]
    fn a_sec1_pem_key_is_read_too() {
        let key = read_key(&vector("csharp-throwaway-key.pem")).unwrap();
        let sec1 = key.to_sec1_pem(LineEnding::CRLF).unwrap();
        let dir = std::env::temp_dir().join(format!("optima-sign-sec1-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key.pem");
        fs::write(&path, format!("\u{feff}{}", sec1.as_str())).unwrap();

        assert_eq!(read_key(path.to_str().unwrap()).unwrap(), key);
        let _ = fs::remove_dir_all(dir);
    }
}

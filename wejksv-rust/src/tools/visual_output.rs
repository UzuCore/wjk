//! Screenshot output is explicit, bounded, policy-checked and never replaces
//! an existing file. It is not returned as a giant base64 tool payload.
use super::{
    Paths,
    transfer_recovery::{Identity, identity},
};
use crate::storage::{atomic_write_new_checked, check_file_state, sha256};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;

pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 4_000_000;

pub struct Target {
    raw: String,
    path: PathBuf,
    parent: PathBuf,
    parent_identity: Identity,
    digest: Option<String>,
}

impl Target {
    pub fn prepare(paths: &Paths, args: &Value, extension: &str) -> Result<Self> {
        if args["confirm"].as_bool() != Some(true) {
            bail!("capture requires confirm=true and an explicit new output_path");
        }
        let raw = args["output_path"]
            .as_str()
            .context("output_path is required")?
            .to_owned();
        let path = paths.resolve(Some(&raw))?;
        #[cfg(windows)]
        for part in path.components() {
            if let std::path::Component::Normal(name) = part {
                let name = name.to_string_lossy();
                if name.contains(':') || name.ends_with([' ', '.']) {
                    bail!(
                        "capture output requires an ordinary path without alternate streams or ambiguous names"
                    );
                }
                let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
                if matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit())
                {
                    bail!("capture output may not use a Windows device name");
                }
            }
        }
        if !path
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.eq_ignore_ascii_case(extension))
        {
            bail!("output_path must end in .{extension}");
        }
        let parent = path.parent().context("output parent missing")?.to_owned();
        if !parent.is_dir() {
            bail!("capture output parent must already exist");
        }
        let parent_identity = identity(&parent)?.context("output parent identity unavailable")?;
        let target = Self {
            raw,
            path,
            parent,
            parent_identity,
            digest: args["instructions_digest"].as_str().map(str::to_owned),
        };
        target.validate(paths)?;
        check_file_state(&target.path, None)?;
        Ok(target)
    }

    fn validate(&self, paths: &Paths) -> Result<()> {
        paths.require_write(&self.path)?;
        paths.require_write(&self.parent)?;
        paths.require_context(
            &[&self.raw],
            std::slice::from_ref(&self.path),
            self.digest.as_deref(),
        )?;
        if identity(&self.parent)?.as_ref() != Some(&self.parent_identity) {
            bail!("output parent changed");
        }
        Ok(())
    }

    pub fn publish(
        self,
        paths: &Paths,
        bytes: &[u8],
        format: &str,
        width: u32,
        height: u32,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if bytes.is_empty()
            || bytes.len() > MAX_IMAGE_BYTES
            || width == 0
            || height == 0
            || u64::from(width) * u64::from(height) > MAX_PIXELS
        {
            bail!("capture exceeds image limits");
        }
        let mut row = self.publish_bytes(paths, bytes, format, MAX_IMAGE_BYTES, check)?;
        row["width"] = json!(width);
        row["height"] = json!(height);
        Ok(row)
    }

    pub(super) fn publish_bytes(
        self,
        paths: &Paths,
        bytes: &[u8],
        format: &str,
        limit: usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        if bytes.is_empty() || bytes.len() > limit {
            bail!("output exceeds byte limit");
        }
        atomic_write_new_checked(&self.path, bytes, || {
            check()?;
            self.validate(paths)
        })?;
        Ok(json!({"output_path":self.path,"format":format,
            "bytes":bytes.len(),"sha256":sha256(bytes),"saved":true,"overwrite":false}))
    }
}

pub fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    if bytes.len() < 33
        || &bytes[..8] != b"\x89PNG\r\n\x1a\n"
        || &bytes[8..12] != 13u32.to_be_bytes().as_slice()
        || &bytes[12..16] != b"IHDR"
    {
        bail!("invalid PNG header");
    }
    Ok((
        u32::from_be_bytes(bytes[16..20].try_into()?),
        u32::from_be_bytes(bytes[20..24].try_into()?),
    ))
}

pub fn bmp_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    if bytes.len() < 54
        || &bytes[..2] != b"BM"
        || u32::from_le_bytes(bytes[2..6].try_into()?) as usize != bytes.len()
        || u32::from_le_bytes(bytes[10..14].try_into()?) != 54
        || u32::from_le_bytes(bytes[14..18].try_into()?) != 40
        || &bytes[26..30] != [1, 0, 32, 0]
        || &bytes[30..34] != [0, 0, 0, 0]
    {
        bail!("invalid capture BMP");
    }
    let w = i32::from_le_bytes(bytes[18..22].try_into()?);
    let h = i32::from_le_bytes(bytes[22..26].try_into()?).unsigned_abs();
    if w <= 0 || h == 0 || u64::from(w as u32) * u64::from(h) * 4 + 54 != bytes.len() as u64 {
        bail!("invalid capture dimensions");
    }
    Ok((w as u32, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PathRule;
    use std::fs;

    fn sample_bmp() -> Vec<u8> {
        let mut bytes = vec![0; 58];
        bytes[..2].copy_from_slice(b"BM");
        bytes[2..6].copy_from_slice(&58u32.to_le_bytes());
        bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
        bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
        bytes[18..22].copy_from_slice(&1i32.to_le_bytes());
        bytes[22..26].copy_from_slice(&(-1i32).to_le_bytes());
        bytes[26..30].copy_from_slice(&[1, 0, 32, 0]);
        bytes[34..38].copy_from_slice(&4u32.to_le_bytes());
        bytes[54..58].copy_from_slice(&[20, 40, 80, 255]);
        bytes
    }

    #[test]
    fn new_capture_guard_preserves_existing_and_replaced_parent() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-visual-{}", uuid::Uuid::new_v4()));
        let public = root.join("public");
        let denied = root.join("denied");
        fs::create_dir_all(&public)?;
        fs::create_dir_all(&denied)?;
        let paths = Paths::new_with_rules(
            root.clone(),
            &root,
            root.join("state"),
            vec![PathRule {
                path: denied.clone(),
                read: true,
                write: false,
            }],
        );
        let bmp = sample_bmp();
        assert_eq!(bmp_dimensions(&bmp)?, (1, 1));
        assert!(bmp_dimensions(&bmp[..57]).is_err());
        let path = public.join("test.bmp");
        let args = json!({"output_path":path,"confirm":true});
        let target = Target::prepare(&paths, &args, "bmp")?;
        fs::write(&path, b"existing")?;
        assert!(
            target
                .publish(&paths, &bmp, "bmp", 1, 1, &|| Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(&path)?, b"existing");
        fs::remove_file(&path)?;
        assert!(
            Target::prepare(
                &paths,
                &json!({"output_path":denied.join("test.bmp"),"confirm":true}),
                "bmp"
            )
            .is_err()
        );
        assert!(Target::prepare(&paths, &json!({"output_path":path}), "bmp").is_err());
        let target = Target::prepare(&paths, &args, "bmp")?;
        fs::rename(&public, root.join("original"))?;
        fs::create_dir(&public)?;
        assert!(
            target
                .publish(&paths, &bmp, "bmp", 1, 1, &|| Ok(()))
                .is_err()
        );
        assert!(!path.exists());
        let target = Target::prepare(&paths, &args, "bmp")?;
        assert!(
            target
                .publish(&paths, &bmp, "bmp", 1, 1, &|| bail!("cancelled"))
                .is_err()
        );
        assert!(!path.exists());
        let result = Target::prepare(&paths, &args, "bmp")?.publish(
            &paths,
            &bmp,
            "bmp",
            1,
            1,
            &|| Ok(()),
        )?;
        assert_eq!(result["sha256"], sha256(&bmp));
        assert_eq!(fs::read(path)?, bmp);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

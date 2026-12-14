//! Explicit, fail-closed security descriptor preservation for staged transfers.
//! Never enable privileges, take ownership, or silently downgrade audit mode.
use anyhow::{Context, Result, bail};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Inherit,
    Access,
    Audit,
}

impl Mode {
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value {
            None | Some("inherit") => Ok(Self::Inherit),
            Some("access") => Ok(Self::Access),
            Some("audit") => Ok(Self::Audit),
            _ => Err(crate::tool_error::user(
                crate::tool_error::ToolErrorKind::InvalidInput,
                "security_mode must be inherit, access, or audit",
            )),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Access => "access",
            Self::Audit => "audit",
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Security::{
            ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
            GROUP_SECURITY_INFORMATION, GetAclInformation, GetKernelObjectSecurity, GetLengthSid,
            GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorGroup,
            GetSecurityDescriptorOwner, GetSecurityDescriptorSacl, IsValidAcl,
            IsValidSecurityDescriptor, IsValidSid, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PROTECTED_SACL_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, SACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
            SE_SACL_PROTECTED, SetKernelObjectSecurity, UNPROTECTED_DACL_SECURITY_INFORMATION,
            UNPROTECTED_SACL_SECURITY_INFORMATION,
        },
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
        },
    };

    // ACCESS_SYSTEM_SECURITY is a requested handle access right, not an elevation.
    const ACCESS_SYSTEM_SECURITY: u32 = 0x0100_0000;
    fn open(path: &Path, access: u32) -> Result<fs::File> {
        let expected = path.canonicalize()?;
        let file = fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if super::super::is_reparse(&file.metadata()?)
            || crate::storage::opened_path(&file)? != expected
        {
            bail!(
                "security descriptor target changed or is a reparse point: {}",
                path.display()
            );
        }
        Ok(file)
    }

    struct Descriptor {
        data: Vec<usize>,
        flags: u32,
    }
    impl Descriptor {
        fn read(path: &Path, mode: Mode) -> Result<Self> {
            let meta = std::fs::symlink_metadata(path)?;
            if super::super::is_reparse(&meta) {
                bail!(
                    "security descriptor target is a reparse point: {}",
                    path.display()
                );
            }
            let flags = OWNER_SECURITY_INFORMATION
                | GROUP_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | if mode == Mode::Audit {
                    SACL_SECURITY_INFORMATION
                } else {
                    0
                };
            let file = open(
                path,
                READ_CONTROL
                    | if mode == Mode::Audit {
                        ACCESS_SYSTEM_SECURITY
                    } else {
                        0
                    },
            )?;
            let mut required = 0u32;
            unsafe {
                GetKernelObjectSecurity(
                    file.as_raw_handle() as _,
                    flags,
                    ptr::null_mut(),
                    0,
                    &mut required,
                );
            }
            if required == 0 || required > 1024 * 1024 {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!(
                        "cannot read bounded security descriptor ({}) for {}",
                        mode.name(),
                        path.display()
                    )
                });
            }
            let mut data = vec![0usize; (required as usize).div_ceil(std::mem::size_of::<usize>())];
            if unsafe {
                GetKernelObjectSecurity(
                    file.as_raw_handle() as _,
                    flags,
                    data.as_mut_ptr().cast(),
                    required,
                    &mut required,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!("cannot read security descriptor for {}", path.display())
                });
            }
            let descriptor = Self { data, flags };
            if unsafe { IsValidSecurityDescriptor(descriptor.ptr()) } == 0 {
                bail!("invalid security descriptor: {}", path.display());
            }
            Ok(descriptor)
        }
        fn ptr(&self) -> PSECURITY_DESCRIPTOR {
            self.data.as_ptr().cast_mut().cast()
        }
        fn fingerprint(&self) -> Result<String> {
            let mut hash = Sha256::new();
            hash.update(self.flags.to_le_bytes());
            let mut control = 0u16;
            let mut revision = 0u32;
            if unsafe { GetSecurityDescriptorControl(self.ptr(), &mut control, &mut revision) } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            // Windows can normalize auto-inheritance provenance bits during SetFileSecurityW.
            // Compare inheritance protection, owner/group, ACL presence/nullness, and every
            // ordered ACE byte (including inherited ACE flags), not descriptor padding.
            let mask = SE_DACL_PROTECTED
                | if self.flags & SACL_SECURITY_INFORMATION != 0 {
                    SE_SACL_PROTECTED
                } else {
                    0
                };
            hash.update((control & mask).to_le_bytes());
            for owner in [true, false] {
                let mut sid: PSID = ptr::null_mut();
                let mut defaulted = 0;
                let ok = unsafe {
                    if owner {
                        GetSecurityDescriptorOwner(self.ptr(), &mut sid, &mut defaulted)
                    } else {
                        GetSecurityDescriptorGroup(self.ptr(), &mut sid, &mut defaulted)
                    }
                };
                if ok == 0 || sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
                    bail!("invalid or missing owner/group SID");
                }
                let size = unsafe { GetLengthSid(sid) };
                hash.update(size.to_le_bytes());
                hash.update(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), size as usize) });
            }
            for audit in [false, true] {
                if audit && self.flags & SACL_SECURITY_INFORMATION == 0 {
                    break;
                }
                let mut acl: *mut ACL = ptr::null_mut();
                let mut present = 0;
                let mut defaulted = 0;
                let ok = unsafe {
                    if audit {
                        GetSecurityDescriptorSacl(
                            self.ptr(),
                            &mut present,
                            &mut acl,
                            &mut defaulted,
                        )
                    } else {
                        GetSecurityDescriptorDacl(
                            self.ptr(),
                            &mut present,
                            &mut acl,
                            &mut defaulted,
                        )
                    }
                };
                if ok == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                hash.update([u8::from(present != 0), u8::from(!acl.is_null())]);
                if present == 0 || acl.is_null() {
                    continue;
                }
                if unsafe { IsValidAcl(acl) } == 0 {
                    bail!("invalid ACL");
                }
                let mut info = ACL_SIZE_INFORMATION::default();
                if unsafe {
                    GetAclInformation(
                        acl,
                        (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                        std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                        AclSizeInformation,
                    )
                } == 0
                {
                    return Err(std::io::Error::last_os_error().into());
                }
                let header = std::mem::size_of::<ACL>();
                let used = info.AclBytesInUse as usize;
                if used < header || used > unsafe { (*acl).AclSize as usize } {
                    bail!("invalid ACL size");
                }
                hash.update([unsafe { (*acl).AclRevision }]);
                hash.update(info.AceCount.to_le_bytes());
                hash.update((used as u32).to_le_bytes());
                hash.update(unsafe {
                    std::slice::from_raw_parts(acl.cast::<u8>().add(header), used - header)
                });
            }
            Ok(hex::encode(hash.finalize()))
        }
        fn apply(&self, destination: &Path) -> Result<()> {
            let mut control = 0u16;
            let mut revision = 0u32;
            if unsafe { GetSecurityDescriptorControl(self.ptr(), &mut control, &mut revision) } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut flags = self.flags
                | if control & SE_DACL_PROTECTED != 0 {
                    PROTECTED_DACL_SECURITY_INFORMATION
                } else {
                    UNPROTECTED_DACL_SECURITY_INFORMATION
                };
            if self.flags & SACL_SECURITY_INFORMATION != 0 {
                flags |= if control & SE_SACL_PROTECTED != 0 {
                    PROTECTED_SACL_SECURITY_INFORMATION
                } else {
                    UNPROTECTED_SACL_SECURITY_INFORMATION
                };
            }
            let file = open(
                destination,
                WRITE_DAC
                    | WRITE_OWNER
                    | if self.flags & SACL_SECURITY_INFORMATION != 0 {
                        ACCESS_SYSTEM_SECURITY
                    } else {
                        0
                    },
            )?;
            if unsafe { SetKernelObjectSecurity(file.as_raw_handle() as _, flags, self.ptr()) } == 0
            {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!(
                        "cannot preserve security descriptor for {}",
                        destination.display()
                    )
                });
            }
            Ok(())
        }
    }

    pub(super) fn snapshot(path: &Path, mode: Mode) -> Result<String> {
        Descriptor::read(path, mode)?.fingerprint()
    }
    pub(super) fn copy(source: &Path, destination: &Path, mode: Mode) -> Result<()> {
        let descriptor = Descriptor::read(source, mode)?;
        let expected = descriptor.fingerprint()?;
        descriptor.apply(destination)?;
        if snapshot(destination, mode)? != expected {
            bail!(
                "security descriptor differs after copy: {}",
                destination.display()
            );
        }
        Ok(())
    }
}

pub(super) fn snapshot(path: &Path, mode: Mode) -> Result<Option<String>> {
    if mode == Mode::Inherit {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        native::snapshot(path, mode).map(Some)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        bail!("security_mode requires Windows")
    }
}

pub(super) fn copy_tree(
    source: &Path,
    destination: &Path,
    mode: Mode,
    progress: Option<&super::transfers::Transfer>,
) -> Result<()> {
    if mode == Mode::Inherit {
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let _ = (source, destination, progress);
        bail!("security_mode requires Windows")
    }
    #[cfg(windows)]
    {
        // Parent first: inherited ACE changes must happen before finalizing children.
        let mut pending = vec![(source.to_path_buf(), destination.to_path_buf())];
        while let Some((from, to)) = pending.pop() {
            if let Some(job) = progress {
                job.check()?;
            }
            let meta = std::fs::symlink_metadata(&from)?;
            let target_meta = std::fs::symlink_metadata(&to)?;
            if super::is_reparse(&meta)
                || super::is_reparse(&target_meta)
                || meta.is_dir() != target_meta.is_dir()
            {
                bail!("security copy tree changed: {}", from.display());
            }
            if meta.is_dir() {
                for child in std::fs::read_dir(&from)? {
                    let child = child?;
                    pending.push((child.path(), to.join(child.file_name())));
                }
            }
            native::copy(&from, &to, mode)?;
        }
        Ok(())
    }
}

pub(super) fn verify_tree(
    source: &Path,
    destination: &Path,
    mode: Mode,
    progress: Option<&super::transfers::Transfer>,
) -> Result<()> {
    if mode == Mode::Inherit {
        return Ok(());
    }
    let mut pending = vec![(source.to_path_buf(), destination.to_path_buf())];
    while let Some((from, to)) = pending.pop() {
        if let Some(job) = progress {
            job.check()?;
        }
        let meta = std::fs::symlink_metadata(&from)?;
        let target_meta = std::fs::symlink_metadata(&to)?;
        if super::is_reparse(&meta)
            || super::is_reparse(&target_meta)
            || meta.is_dir() != target_meta.is_dir()
            || snapshot(&from, mode)? != snapshot(&to, mode)?
        {
            bail!(
                "security descriptor verification failed: {}",
                from.display()
            );
        }
        if meta.is_dir() {
            let mut count = 0;
            for child in std::fs::read_dir(&from)? {
                let child = child?;
                pending.push((child.path(), to.join(child.file_name())));
                count += 1;
            }
            if std::fs::read_dir(&to)?.count() != count {
                bail!("security copy tree membership changed: {}", from.display());
            }
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn protected_access_security_preserved_and_drift_detected() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-security-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        let target = root.join("target");
        fs::create_dir_all(&source)?;
        fs::create_dir_all(&target)?;
        let from = source.join("file.bin");
        let to = target.join("file.bin");
        fs::write(&from, b"source")?;
        fs::write(&to, b"source")?;
        for path in [&source, &from] {
            let result = Command::new("icacls.exe")
                .arg(path)
                .arg("/inheritance:d")
                .output()?;
            assert!(result.status.success(), "{result:?}");
        }
        assert_ne!(snapshot(&from, Mode::Access)?, snapshot(&to, Mode::Access)?);
        copy_tree(&source, &target, Mode::Access, None)?;
        verify_tree(&source, &target, Mode::Access, None)?;
        assert_eq!(
            snapshot(&source, Mode::Access)?,
            snapshot(&target, Mode::Access)?
        );
        assert_eq!(snapshot(&from, Mode::Access)?, snapshot(&to, Mode::Access)?);
        assert_eq!(fs::read(&to)?, b"source");
        let result = Command::new("icacls.exe")
            .arg(&to)
            .arg("/inheritance:e")
            .output()?;
        assert!(result.status.success(), "{result:?}");
        assert!(verify_tree(&source, &target, Mode::Access, None).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn audit_mode_is_not_silently_downgraded() -> Result<()> {
        let root = std::env::temp_dir().join(format!("webjk-audit-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let from = root.join("source.bin");
        let to = root.join("target.bin");
        fs::write(&from, b"source")?;
        fs::write(&to, b"target")?;
        let before = snapshot(&to, Mode::Access)?;
        match snapshot(&from, Mode::Audit) {
            Ok(expected) => {
                copy_tree(&from, &to, Mode::Audit, None)?;
                assert_eq!(snapshot(&to, Mode::Audit)?, expected);
            }
            Err(_) => {
                assert!(copy_tree(&from, &to, Mode::Audit, None).is_err());
                assert_eq!(snapshot(&to, Mode::Access)?, before);
            }
        }
        assert_eq!(fs::read(&to)?, b"target");
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

//! Kernel error type and conversion to Linux `errno`.

use kernel_abi::Errno;

/// Internal kernel error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelError {
    NoMemory,
    InvalidArgument,
    NotSupported,
    Fault,
    Busy,
    Io,
    Corrupted,
    PermissionDenied,
    NotFound,
    AlreadyExists,
    WouldBlock,
    Interrupted,
    Timeout,
    Abi(Errno),
}

impl KernelError {
    /// Map to the userspace-visible error.
    pub const fn as_errno(self) -> Errno {
        match self {
            Self::NoMemory => Errno::ENOMEM,
            Self::InvalidArgument => Errno::EINVAL,
            Self::NotSupported => Errno::ENOSYS,
            Self::Fault => Errno::EFAULT,
            Self::Busy => Errno::EBUSY,
            Self::Io => Errno::EIO,
            Self::Corrupted => Errno::EIO,
            Self::PermissionDenied => Errno::EACCES,
            Self::NotFound => Errno::ENOENT,
            Self::AlreadyExists => Errno::EEXIST,
            Self::WouldBlock => Errno::EAGAIN,
            Self::Interrupted => Errno::EINTR,
            Self::Timeout => Errno::ETIMEDOUT,
            Self::Abi(errno) => errno,
        }
    }
}

impl From<Errno> for KernelError {
    fn from(value: Errno) -> Self {
        Self::Abi(value)
    }
}

/// Result type used inside the kernel.
pub type KernelResult<T> = core::result::Result<T, KernelError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_to_errno() {
        assert_eq!(KernelError::NoMemory.as_errno(), Errno::ENOMEM);
        assert_eq!(KernelError::InvalidArgument.as_errno(), Errno::EINVAL);
        assert_eq!(KernelError::NotSupported.as_errno(), Errno::ENOSYS);
        assert_eq!(KernelError::from(Errno::EACCES).as_errno(), Errno::EACCES);
    }
}

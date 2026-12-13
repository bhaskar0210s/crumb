//! libSystem: the C library calls Crumb makes. Struct layouts follow the arm64 macOS headers; the
//! asserts below check the fields that are read.

use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Stat {
    pub st_dev: i32,
    pub st_mode: u16,
    pub st_nlink: u16,
    pub st_ino: u64,
    pub st_uid: u32,
    pub st_gid: u32,
    pub st_rdev: i32,
    pub st_atimespec: Timespec,
    pub st_mtimespec: Timespec,
    pub st_ctimespec: Timespec,
    pub st_birthtimespec: Timespec,
    pub st_size: i64,
    pub st_blocks: i64,
    pub st_blksize: i32,
    pub st_flags: u32,
    pub st_gen: u32,
    pub st_lspare: i32,
    pub st_qspare: [i64; 2],
}

/// `struct dirent` with 64-bit inodes (the only layout on arm64).
#[repr(C)]
pub struct Dirent {
    pub d_ino: u64,
    pub d_seekoff: u64,
    pub d_reclen: u16,
    pub d_namlen: u16,
    pub d_type: u8,
    pub d_name: [c_char; 1024],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

/// CommonCrypto's `CC_SHA256_CTX`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Sha256Context {
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u32; 16],
}

const _: () = {
    assert!(size_of::<Stat>() == 144 && offset_of!(Stat, st_mode) == 4 && offset_of!(Stat, st_size) == 96);
    assert!(offset_of!(Dirent, d_namlen) == 18 && offset_of!(Dirent, d_name) == 21);
    assert!(size_of::<PollFd>() == 8);
    assert!(size_of::<Sha256Context>() == 104);
};

#[link(name = "System")]
unsafe extern "C" {
    pub fn malloc(size: usize) -> *mut c_void;
    pub fn calloc(count: usize, size: usize) -> *mut c_void;
    pub fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    pub fn free(ptr: *mut c_void);
    pub fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
    pub fn posix_memalign(out: *mut *mut c_void, alignment: usize, size: usize) -> i32;
    pub fn abort() -> !;
    pub fn exit(status: i32) -> !;

    pub fn strtod_l(s: *const c_char, end: *mut *mut c_char, locale: *mut c_void) -> f64;
    pub fn memchr(s: *const c_void, c: i32, n: usize) -> *mut c_void;
    pub fn strlen(s: *const c_char) -> usize;
    pub fn strcmp(a: *const c_char, b: *const c_char) -> i32;
    pub fn atoi(s: *const c_char) -> i32;
    pub fn getenv(name: *const c_char) -> *const c_char;
    pub fn setenv(name: *const c_char, value: *const c_char, overwrite: i32) -> i32;
    pub fn getpid() -> i32;
    pub fn _NSGetEnviron() -> *mut *const *const c_char;
    pub fn clock_gettime_nsec_np(clock: u32) -> u64;

    pub fn open(path: *const c_char, flags: i32, ...) -> i32;
    pub fn close(fd: i32) -> i32;
    pub fn read(fd: i32, buffer: *mut c_void, count: usize) -> isize;
    pub fn write(fd: i32, buffer: *const c_void, count: usize) -> isize;
    pub fn fsync(fd: i32) -> i32;
    pub fn fstat(fd: i32, st: *mut Stat) -> i32;
    pub fn stat(path: *const c_char, st: *mut Stat) -> i32;
    pub fn access(path: *const c_char, mode: i32) -> i32;
    pub fn unlink(path: *const c_char) -> i32;
    pub fn rename(from: *const c_char, to: *const c_char) -> i32;
    pub fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
    pub fn mkdir(path: *const c_char, mode: u16) -> i32;
    pub fn rmdir(path: *const c_char) -> i32;
    pub fn chdir(path: *const c_char) -> i32;
    pub fn mkdtemp(template: *mut c_char) -> *mut c_char;
    pub fn opendir(path: *const c_char) -> *mut c_void;
    pub fn readdir(dir: *mut c_void) -> *mut Dirent;
    pub fn closedir(dir: *mut c_void) -> i32;
    pub fn fcntl(fd: i32, command: i32, ...) -> i32;
    pub fn pipe(fds: *mut i32) -> i32;
    pub fn poll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;
    pub fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    pub fn kill(pid: i32, signal: i32) -> i32;
    pub fn usleep(microseconds: u32) -> i32;
    pub fn __error() -> *mut i32;

    pub fn posix_spawn(
        pid: *mut i32,
        path: *const c_char,
        actions: *const *mut c_void,
        attributes: *const *mut c_void,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> i32;
    pub fn posix_spawn_file_actions_init(actions: *mut *mut c_void) -> i32;
    pub fn posix_spawn_file_actions_addopen(
        actions: *mut *mut c_void,
        fd: i32,
        path: *const c_char,
        flags: i32,
        mode: u16,
    ) -> i32;
    pub fn posix_spawn_file_actions_adddup2(actions: *mut *mut c_void, fd: i32, new_fd: i32) -> i32;
    pub fn posix_spawn_file_actions_destroy(actions: *mut *mut c_void) -> i32;
    pub fn posix_spawnattr_init(attributes: *mut *mut c_void) -> i32;
    pub fn posix_spawnattr_setflags(attributes: *mut *mut c_void, flags: i16) -> i32;
    pub fn posix_spawnattr_setsigmask(attributes: *mut *mut c_void, mask: *const u32) -> i32;
    pub fn posix_spawnattr_setsigdefault(attributes: *mut *mut c_void, mask: *const u32) -> i32;
    pub fn posix_spawnattr_destroy(attributes: *mut *mut c_void) -> i32;
    pub fn posix_spawnattr_setpgroup(attributes: *mut *mut c_void, group: i32) -> i32;

    pub fn CC_SHA256_Init(context: *mut Sha256Context) -> i32;
    pub fn CC_SHA256_Update(context: *mut Sha256Context, data: *const c_void, length: u32) -> i32;
    pub fn CC_SHA256_Final(digest: *mut u8, context: *mut Sha256Context) -> i32;

    pub safe fn floor(x: f64) -> f64;
    pub safe fn ceil(x: f64) -> f64;
    pub safe fn round(x: f64) -> f64;
    pub safe fn sin(x: f64) -> f64;
    pub safe fn cos(x: f64) -> f64;
}

pub const O_RDONLY: i32 = 0;
pub const O_WRONLY: i32 = 1;
pub const O_NONBLOCK: i32 = 4;
pub const O_CREAT: i32 = 0x200;
pub const O_TRUNC: i32 = 0x400;
pub const O_CLOEXEC: i32 = 0x0100_0000;
pub const F_OK: i32 = 0;
pub const F_SETFL: i32 = 4;
pub const F_SETNOSIGPIPE: i32 = 73;
pub const EINTR: i32 = 4;
pub const EAGAIN: i32 = 35;
pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;
pub const WNOHANG: i32 = 1;
pub const SIGKILL: i32 = 9;
pub const SIGPIPE: i32 = 13;
pub const POSIX_SPAWN_SETPGROUP: i16 = 2;
pub const POSIX_SPAWN_SETSIGDEF: i16 = 4;
pub const POSIX_SPAWN_SETSIGMASK: i16 = 8;
pub const POSIX_SPAWN_CLOEXEC_DEFAULT: i16 = 0x4000;
pub const CLOCK_MONOTONIC: u32 = 6;
pub const CLOCK_UPTIME_RAW: u32 = 8;
pub const RENAME_SWAP: u32 = 2;
pub const S_IFMT: u16 = 0o170000;
pub const S_IFDIR: u16 = 0o040000;

pub fn errno() -> i32 {
    unsafe { *__error() }
}

/// A zero-filled C struct.
pub fn zeroed<T: Copy>() -> T {
    unsafe { core::mem::zeroed() }
}

pub fn monotonic_ms() -> i64 {
    (unsafe { clock_gettime_nsec_np(CLOCK_MONOTONIC) } / 1_000_000) as i64
}

/// Seconds on the clock that stops while the Mac sleeps (CACurrentMediaTime's).
pub fn uptime_seconds() -> f64 {
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) as f64 / 1e9 }
}

/// A NUL-terminated copy of `s`, for C calls.
pub fn c_path(s: &str) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::with_capacity(s.len() + 1);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    out
}

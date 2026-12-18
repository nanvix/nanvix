// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Tests that the first character selects how the file is opened, and that `+`, `e`, and `x` refine
/// it wherever they are after the first character, together with `b`.
#[test]
fn mode_flags() {
    const READ: c_int = O_RDONLY;
    const WRITE: c_int = O_WRONLY | O_CREAT | O_TRUNC;
    const APPEND: c_int = O_WRONLY | O_CREAT | O_APPEND;
    let cases: [(&[u8], c_int, bool); 16] = [
        (b"r", READ, true),
        (b"rb", READ, true),
        (b"r+", O_RDWR, false),
        (b"rb+", O_RDWR, false),
        (b"rbe+", O_RDWR | O_CLOEXEC, false),
        (b"re", READ | O_CLOEXEC, true),
        (b"rx", READ, true),
        (b"w", WRITE, false),
        (b"w+", O_RDWR | O_CREAT | O_TRUNC, false),
        (b"wbe", WRITE | O_CLOEXEC, false),
        (b"wx", WRITE | O_EXCL, false),
        (b"wb+x", O_RDWR | O_CREAT | O_TRUNC | O_EXCL, false),
        (b"a", APPEND, false),
        (b"ae", APPEND | O_CLOEXEC, false),
        (b"axe", APPEND | O_EXCL | O_CLOEXEC, false),
        (b"a+x", O_RDWR | O_CREAT | O_APPEND | O_EXCL, false),
    ];
    for (mode, flags, read_only) in cases {
        let parsed: Option<OpenMode> = OpenMode::parse(mode);
        assert_eq!(parsed, Some(OpenMode { flags, read_only }), "mode {mode:?}");
    }
}

/// Tests that a mode that does not start with `r`, `w`, or `a` is rejected.
#[test]
fn invalid_mode() {
    for mode in [&b""[..], b"x", b"+r", b"b", b"er"] {
        assert_eq!(OpenMode::parse(mode), None, "mode {mode:?}");
    }
}

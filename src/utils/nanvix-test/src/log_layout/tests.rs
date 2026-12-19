// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    env,
    fs,
    process,
};

#[test]
fn tests_that_share_a_program_keep_their_own_logs() {
    let base_dir: PathBuf =
        env::temp_dir().join(format!("nanvix-test-log-layout-{}", process::id()));
    let program: &str = "./bin/test.elf";

    let first: TestLogLayout = TestLogLayout::for_program(&base_dir, "terminal", program)
        .expect("failed to create the log layout of the first test");
    let first_stdout: PathBuf = first.allocate_runner_logs(Some(0)).stdout;
    write(&first_stdout, "first").expect("failed to write the log of the first test");

    // The next test of the program runs, say once the first one timed out.
    let second: TestLogLayout = TestLogLayout::for_program(&base_dir, "terminal", program)
        .expect("failed to create the log layout of the second test");
    write(second.allocate_runner_logs(Some(0)).stdout, "second")
        .expect("failed to write the log of the second test");

    let kept: String =
        fs::read_to_string(&first_stdout).expect("the log of the first test is gone");
    let _ = fs::remove_dir_all(&base_dir);
    assert_eq!(kept, "first", "a test overwrote the logs of an earlier test of its program");
}

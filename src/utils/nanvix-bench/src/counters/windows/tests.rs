// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[tokio::test]
async fn spawned_counters_read_the_cycle_time_of_an_exited_child() {
    let mut command: Command = Command::new("cmd");
    command.args(["/c", "exit"]);

    let (mut child, counters): (Child, Result<Counters, String>) =
        spawn(&Config, &mut command).expect("failed to spawn the child");
    let counters: Counters = counters.expect("failed to keep a handle of the child");
    child.wait().await.expect("failed to wait for the child");

    // tokio closed its handle of the child once it saw the child exit.
    assert!(child.raw_handle().is_none(), "tokio still holds a handle of the child");
    let end: Vec<Value> = counters.read().expect("failed to read the cycle time");
    assert!(end[0].count > 0, "no cycle time: {end:?}");
}

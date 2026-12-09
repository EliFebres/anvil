//! A program Anvil started does not outlive Anvil.
//!
//! The test starts a copy of this test program that stands in for Anvil:
//! it enters the job (`anvil_core::job`), starts a long-running program
//! and waits. The test then ends that copy the hard way, as a crash or
//! Task Manager would, and looks for the program it started. A second
//! copy that does not enter the job shows the difference: its program
//! lives on, so the test would notice a job that does nothing.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Tells the helper below that it was started by a test here, and how.
const ROLE: &str = "ANVIL_TEST_JOB_ROLE";

/// What the stand-in prints before the process id of its child.
const MARK: &str = "started-child ";

/// A command with the environment every child of Anvil gets.
fn clean(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(anvil_types::child_env::vars());
    command
}

/// Whether a process with this id is running.
fn is_running(pid: u32) -> bool {
    let output = clean("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist runs");
    String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
}

/// Not a test of its own: the stand-in for Anvil. Without the role it
/// returns at once, so running the ignored tests by hand does nothing.
#[test]
#[ignore = "started by the tests of this file"]
fn stand_in_for_anvil() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    if role == "in-job" {
        anvil_core::job::end_children_with_anvil().expect("the job is entered");
    }
    let mut child = clean("ping")
        .args(["-n", "120", "127.0.0.1"])
        .stdout(Stdio::null())
        .spawn()
        .expect("ping starts");
    println!("{MARK}{}", child.id());
    // Stands in for a session at work: it lasts as long as its child.
    let _ = child.wait();
}

/// Starts the stand-in and waits for the id of the program it started.
fn start_stand_in(role: &str) -> (Child, u32) {
    let mut stand_in = Command::new(std::env::current_exe().expect("this test program"));
    stand_in
        .env_clear()
        .envs(anvil_types::child_env::vars())
        .env(ROLE, role)
        .args(["--ignored", "--exact", "stand_in_for_anvil", "--nocapture"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut stand_in = stand_in.spawn().expect("the stand-in starts");
    let stdout = stand_in.stdout.take().expect("piped");
    let pid = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.split_once(MARK)?.1.trim().parse::<u32>().ok())
        .expect("the stand-in names its child");
    (stand_in, pid)
}

/// Whether the process is gone within ten seconds.
fn ends_soon(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !is_running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[test]
fn a_started_program_ends_when_anvil_is_ended_from_outside() {
    let (mut stand_in, child) = start_stand_in("in-job");
    assert!(is_running(child), "the program runs while Anvil runs");
    stand_in.kill().expect("the stand-in is ended");
    stand_in.wait().expect("it is gone");
    assert!(
        ends_soon(child),
        "process {child} outlived the Anvil that started it"
    );
}

#[test]
fn without_the_job_a_started_program_would_live_on() {
    let (mut stand_in, child) = start_stand_in("no-job");
    stand_in.kill().expect("the stand-in is ended");
    stand_in.wait().expect("it is gone");
    std::thread::sleep(Duration::from_secs(1));
    let survived = is_running(child);
    let _ = clean("taskkill")
        .args(["/PID", &child.to_string(), "/F"])
        .output();
    assert!(
        survived,
        "the control shows nothing: the program ended without a job"
    );
}

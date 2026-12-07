use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
fn spawn(group: bool) -> std::io::Result<std::process::Child> {
    let mut c = Command::new("/bin/sleep");
    c.arg("0").stdin(Stdio::null()).stdout(Stdio::null());
    if group { c.process_group(0); }
    unsafe { c.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) }); }
    c.spawn()
}
fn main() {
    println!("process_group(0)+setsid: {:?}", spawn(true).map(|_| "ok").map_err(|e| e.to_string()));
    println!("setsid only:             {:?}", spawn(false).map(|_| "ok").map_err(|e| e.to_string()));
}

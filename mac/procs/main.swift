// hyperhq-procs: prints every process as JSON, for the runner's cleanup after a run.
//
// All of it comes from the kernel, also for root's processes. `ps` and `lsof` do not do: a program
// chooses the name in `ps`, can add rows with a newline in its file name, and can put another file
// first in `lsof` (all tried). Rust would need `unsafe` for these calls, which HyperHQ forbids.

import Darwin
import Foundation

struct Proc: Encodable {
    let pid: Int32
    let ppid: Int32
    let uid: UInt32
    /// Seconds and microseconds: with the pid it names one process, because pids are reused.
    let start: String
    /// The program's real path. Missing for the kernel and for processes that just ended.
    let path: String?
}

func fail(_ call: String) -> Never {
    perror(call)
    exit(1)
}

func path(of pid: Int32) -> String? {
    var buffer = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
    return proc_pidpath(pid, &buffer, UInt32(buffer.count)) > 0 ? String(cString: buffer) : nil
}

let stride = MemoryLayout<kinfo_proc>.stride
var name = [CTL_KERN, KERN_PROC, KERN_PROC_ALL]
var list: [kinfo_proc] = []
var size = 0
while true {
    if sysctl(&name, 3, nil, &size, nil, 0) != 0 { fail("sysctl") }
    // Room for processes that start before the next call.
    list = [kinfo_proc](repeating: kinfo_proc(), count: size / stride * 5 / 4 + 16)
    size = list.count * stride
    if sysctl(&name, 3, &list, &size, nil, 0) == 0 { break }
    if errno != ENOMEM { fail("sysctl") }
}

let procs = list.prefix(size / stride).map { info in
    let pid = info.kp_proc.p_pid
    let start = info.kp_proc.p_un.__p_starttime
    return Proc(
        pid: pid,
        ppid: info.kp_eproc.e_ppid,
        uid: info.kp_eproc.e_ucred.cr_uid,
        start: "\(start.tv_sec).\(start.tv_usec)",
        path: path(of: pid))
}
FileHandle.standardOutput.write(try JSONEncoder().encode(procs))

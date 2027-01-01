"""Read-only Win32 thread snapshots of one caller-tracked process.

Use snapshot(pid) twice and compare(before, after). No background sampler.
Thread identities use (TID, creation FILETIME). FILETIMEs are decimal strings
to survive JSON readers with IEEE-754 numbers. CPU counters are 100 ns units.
"""
import ctypes as c
from ctypes import wintypes as w
import time


class _ThreadInfo(c.Structure):
    # SYSTEM_THREAD_INFORMATION, returned by ThreadSystemThreadInformation (40).
    _fields_ = [
        ("kernel", c.c_int64), ("user", c.c_int64), ("created", c.c_int64),
        ("wait_time", w.ULONG), ("start", c.c_void_p),
        ("pid", c.c_size_t), ("tid", c.c_size_t),
        ("priority", w.LONG), ("base_priority", w.LONG),
        ("switches", w.ULONG), ("state", w.ULONG), ("reason", w.ULONG),
    ]


_kernel = c.WinDLL("kernel32", use_last_error=True)
_nt = c.WinDLL("ntdll")


def _api(dll, name, result, *args):
    fn = getattr(dll, name)
    fn.restype, fn.argtypes = result, args
    return fn


_H, _U = w.HANDLE, w.ULONG
_open_process = _api(_kernel, "OpenProcess", _H, _U, w.BOOL, _U)
_open_thread = _api(_kernel, "OpenThread", _H, _U, w.BOOL, _U)
_owner = _api(_kernel, "GetProcessIdOfThread", _U, _H)
_close = _api(_kernel, "CloseHandle", w.BOOL, _H)
_times = _api(_kernel, "GetProcessTimes", w.BOOL, _H, *([c.POINTER(w.FILETIME)] * 4))
_next = _api(_nt, "NtGetNextThread", w.LONG, _H, _H, _U, _U, _U, c.POINTER(_H))
_query = _api(_nt, "NtQueryInformationThread", w.LONG, _H, _U, c.c_void_p, _U, c.POINTER(_U))
_error = _api(_nt, "RtlNtStatusToDosError", _U, w.LONG)
_module = _api(_kernel, "K32GetMappedFileNameW", _U, _H, c.c_void_p, w.LPWSTR, _U)
_free = _api(_kernel, "LocalFree", _H, _H)
_description = (_api(_kernel, "GetThreadDescription", w.LONG, _H, c.POINTER(w.LPWSTR))
                if hasattr(_kernel, "GetThreadDescription") else None)

_STATES = "Initialized Ready Running Standby Terminated Waiting Transition DeferredReady GateWaitObsolete WaitingForProcessInSwap".split()
_REASONS = (
    "Executive FreePage PageIn PoolAllocation DelayExecution Suspended UserRequest "
    "WrExecutive WrFreePage WrPageIn WrPoolAllocation WrDelayExecution WrSuspended "
    "WrUserRequest WrEventPair WrQueue WrLpcReceive WrLpcReply WrVirtualMemory WrPageOut "
    "WrRendezvous WrKeyedEvent WrTerminated WrProcessInSwap WrCpuRateControl WrCalloutStack "
    "WrKernel WrResource WrPushLock WrMutex WrQuantumEnd WrDispatchInt WrPreempted WrYieldExecution "
    "WrFastMutex WrGuardedMutex WrRundown WrAlertByThreadId WrDeferredPreempt WrPhysicalFault "
    "WrIoRing WrMdlCache WrRcu"
).split()


def _process_times(process):
    values = [w.FILETIME() for _ in range(4)]
    if not _times(process, *(c.byref(value) for value in values)):
        raise c.WinError(c.get_last_error())
    created, exited, kernel, user = [(v.dwHighDateTime << 32) | v.dwLowDateTime for v in values]
    if exited:
        raise ProcessLookupError("tracked process has exited")
    return str(created), kernel, user


def _name(thread):
    text = w.LPWSTR()
    if _description and _description(thread, c.byref(text)) >= 0 and text:
        try:
            return text.value or None
        finally:
            _free(c.cast(text, _H))
    return None


def _start_module(process, info):
    # Keep the enumeration cursor open. Request the optional stronger query
    # permission separately so an inaccessible start address cannot hide a thread.
    thread = _open_thread(0x40, False, info.tid)  # THREAD_QUERY_INFORMATION
    if not thread:
        return None
    try:
        address = c.c_void_p()
        if _owner(thread) != info.pid or _query(thread, 9, c.byref(address), c.sizeof(address), None):
            return None
        if not address:
            return None
        path = c.create_unicode_buffer(1024)
        length = _module(process, address, path, len(path))
        if 0 < length < len(path):
            return path.value.rsplit("\\", 1)[-1]
        return None
    finally:
        _close(thread)


def snapshot(pid):
    """Enumerate only threads of the specified live PID. Fail on any required query error."""
    if type(pid) is not int or not 0 < pid <= 0xFFFFFFFF:
        raise ValueError("a positive Win32 process ID is required")
    started = time.perf_counter_ns()
    process = _open_process(0x400, False, pid)  # PROCESS_QUERY_INFORMATION, no VM reads
    if not process:
        raise c.WinError(c.get_last_error())
    cursor = _H()
    rows = []
    try:
        created, kernel, user = _process_times(process)
        while True:
            thread = _H()
            status = _next(process, cursor, 0x800, 0, 0, c.byref(thread))  # THREAD_QUERY_LIMITED_INFORMATION
            if status & 0xFFFFFFFF == 0x8000001A:  # STATUS_NO_MORE_ENTRIES
                break
            if status:
                raise c.WinError(_error(status))
            if cursor:
                _close(cursor)
            cursor = thread
            info = _ThreadInfo()
            size = _U()
            status = _query(cursor, 40, c.byref(info), c.sizeof(info), c.byref(size))
            if status:
                raise c.WinError(_error(status))
            if size.value != c.sizeof(info) or info.pid != pid or not info.tid or not info.created:
                raise RuntimeError("thread identity or structure mismatch")
            rows.append(dict(
                tid=info.tid, created100ns=str(info.created), kernel100ns=info.kernel,
                user100ns=info.user, switches=info.switches, description=_name(cursor),
                startModule=_start_module(process, info), state=info.state,
                stateName=_STATES[info.state] if info.state < len(_STATES) else None,
                waitReason=info.reason,
                waitReasonName=_REASONS[info.reason] if info.state == 5 and info.reason < len(_REASONS) else None,
            ))
        _process_times(process)
        if not rows:
            raise RuntimeError("no queryable threads")
        return dict(pid=pid, created100ns=created, startNs=started, endNs=time.perf_counter_ns(),
                    kernel100ns=kernel, user100ns=user, threads=rows)
    finally:
        if cursor:
            _close(cursor)
        _close(process)


def _index(sample):
    rows = {(r["tid"], r["created100ns"]): r for r in sample["threads"]}
    if len(rows) != len(sample["threads"]):
        raise ValueError("duplicate thread identity")
    return rows


def compare(before, after):
    """Endpoint comparison. Exited threads have no final counters. Short-lived threads
    between both snapshots are unobservable. Never equate switches with timer wakeups.
    """
    if (before["pid"], before["created100ns"]) != (after["pid"], after["created100ns"]):
        raise ValueError("different process or recycled PID")
    if after["startNs"] < before["endNs"]:
        raise ValueError("overlapping or out-of-order samples")
    first, last = _index(before), _index(after)
    stable = []
    for key in sorted(first.keys() & last.keys()):
        old, new = first[key], last[key]
        kernel = new["kernel100ns"] - old["kernel100ns"]
        user = new["user100ns"] - old["user100ns"]
        if kernel < 0 or user < 0:
            raise ValueError("thread CPU counters went backwards")
        stable.append(dict(
            tid=new["tid"], created100ns=new["created100ns"],
            description=new["description"] or old["description"],
            startModule=new["startModule"] or old["startModule"],
            kernel100ns=kernel, user100ns=user,
            switches=(new["switches"] - old["switches"]) & 0xFFFFFFFF,
            counterWrapped=new["switches"] < old["switches"],
            beforeState=old["stateName"], afterState=new["stateName"],
            beforeWaitReason=old["waitReason"], afterWaitReason=new["waitReason"],
            beforeWaitName=old["waitReasonName"], afterWaitName=new["waitReasonName"],
        ))
    stable.sort(key=lambda item: (-item["switches"], item["tid"]))
    added = [last[key] for key in sorted(last.keys() - first.keys())]
    exited = [first[key] for key in sorted(first.keys() - last.keys())]
    return dict(
        pid=before["pid"], created100ns=before["created100ns"],
        elapsedMs=(after["startNs"] - before["startNs"]) / 1e6,
        snapshotMs=[(s["endNs"] - s["startNs"]) / 1e6 for s in (before, after)],
        processKernel100ns=after["kernel100ns"] - before["kernel100ns"],
        processUser100ns=after["user100ns"] - before["user100ns"],
        beforeCount=len(first), afterCount=len(last), stableCount=len(stable),
        addedCount=len(added), exitedCount=len(exited),
        stableSwitches=sum(r["switches"] for r in stable),
        stableKernel100ns=sum(r["kernel100ns"] for r in stable),
        stableUser100ns=sum(r["user100ns"] for r in stable),
        addedSwitchesSinceCreation=sum(r["switches"] for r in added),
        stable=stable, added=added, exitedLastSeen=exited,
    )

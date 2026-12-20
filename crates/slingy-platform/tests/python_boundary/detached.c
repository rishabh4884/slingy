// Lifecycle experiment for macOS only. No PID, program or identity comes
// from the caller. All three processes run this fixed, trusted program.
#include <bsm/libbsm.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static void deadline(unsigned seconds) {
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGALRM);
    if (signal(SIGALRM, SIG_DFL) == SIG_ERR ||
        sigprocmask(SIG_UNBLOCK, &set, NULL) != 0) _exit(10);
    alarm(seconds);
}

static void launch(int report, int peer, int control, int lease) {
    close(STDIN_FILENO);
    close(STDOUT_FILENO);
    deadline(12);
    int owner[2];
    if (setsid() < 0 || pipe(owner) < 0) _exit(11);
    pid_t worker = fork();
    if (worker < 0) _exit(12);
    if (worker == 0) {
        // A last resort only if both the controller and the guardian die.
        // Normal and disconnected cleanup must finish before this timer.
        deadline(7);
        close(report);
        close(control);
        close(owner[1]);
        if (setsid() < 0 || signal(SIGTERM, SIG_IGN) == SIG_ERR ||
            flock(lease, LOCK_EX | LOCK_NB) != 0) _exit(13);
        // This endpoint has exactly one sender. Stay parked until the
        // direct parent disappears, then shed every communication channel.
        char byte;
        if (write(peer, "R", 1) != 1 || read(owner[0], &byte, 1) != 0 ||
            write(peer, "L", 1) != 1) _exit(14);
        close(peer);
        close(owner[0]);
        for (;;) pause();
    }
    close(lease);
    close(peer);
    close(owner[0]);
    char byte;
    if (write(report, &worker, sizeof worker) != sizeof worker ||
        read(control, &byte, 1) != 1 || byte != 'X' ||
        waitpid(worker, NULL, WNOHANG) != 0) _exit(15);
    // Simulate abrupt launcher loss. No wait, cleanup or forwarded signal.
    _exit(42);
}

static int belongs(pid_t launcher, pid_t worker) {
    struct proc_bsdinfo info;
    return worker > 1 && worker != launcher &&
        proc_pidinfo(worker, PROC_PIDTBSDINFO, 0, &info, sizeof info) == sizeof info &&
        info.pbi_ppid == (uint32_t)launcher && info.pbi_pid == (uint32_t)worker &&
        info.pbi_uid == geteuid() && getsid(worker) == worker;
}

static int identity(int peer, pid_t worker, audit_token_t *token) {
    socklen_t len = sizeof *token;
    return getsockopt(peer, SOL_LOCAL, LOCAL_PEERTOKEN, token, &len) == 0 &&
        len == sizeof *token && audit_token_to_pid(*token) == worker &&
        audit_token_to_euid(*token) == geteuid();
}

int main(void) {
    deadline(10);
    int report[2], peer[2], control[2];
    int lease = open("worker", O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW, 0600);
    if (lease < 0 || pipe(report) < 0 || pipe(control) < 0 ||
        socketpair(AF_UNIX, SOCK_STREAM, 0, peer) != 0) return 20;
    pid_t launcher = fork();
    if (launcher < 0) return 21;
    if (launcher == 0) {
        close(report[0]);
        close(peer[0]);
        close(control[1]);
        launch(report[1], peer[1], control[0], lease);
    }
    close(lease);
    close(report[1]);
    close(peer[1]);
    close(control[0]);

    // Cross-check the trusted launcher's fork result with the kernel's
    // identity for the socket writer while both are still alive. Install
    // the exit watch between two checks, before permitting parent exit.
    pid_t worker;
    char byte;
    audit_token_t first, token;
    if (read(report[0], &worker, sizeof worker) != sizeof worker ||
        read(peer[0], &byte, 1) != 1 || byte != 'R') return 22;
    // A different member of this very family must fail both checks.
    if (!belongs(launcher, worker) || belongs(getpid(), worker) ||
        identity(peer[0], launcher, &first)) return 23;
    if (!identity(peer[0], worker, &first)) return 24;
    int queue = kqueue();
    struct kevent watch, event;
    EV_SET(&watch, worker, EVFILT_PROC, EV_ADD | EV_CLEAR,
           NOTE_EXIT | NOTE_EXEC | NOTE_FORK, 0, NULL);
    if (queue < 0 || kevent(queue, &watch, 1, NULL, 0, NULL) != 0) return 25;
    if (!identity(peer[0], worker, &token) ||
        memcmp(&first, &token, sizeof token) != 0 || !belongs(launcher, worker) ||
        waitpid(launcher, NULL, WNOHANG) != 0) return 26;
    int status;
    if (write(control[1], "X", 1) != 1 ||
        waitpid(launcher, &status, 0) != launcher ||
        !WIFEXITED(status) || WEXITSTATUS(status) != 42) return 27;
    if (read(peer[0], &byte, 1) != 1 || byte != 'L' ||
        read(peer[0], &byte, 1) != 0) return 28;

    // Test-only libproc API. Never fall back to signalling a numeric PID.
    if (proc_signal_with_audittoken(&token, SIGTERM) != 0) return 29;
    struct timespec grace = { .tv_nsec = 100000000 };
    if (kevent(queue, NULL, 0, &event, 1, &grace) != 0) return 30;
    // Rust independently checks the worker lock and reservation here. If
    // the controller has already disappeared, finish cleanup autonomously.
    // Never give the controller's channel to the worker.
    if (signal(SIGPIPE, SIG_IGN) == SIG_ERR) return 31;
    int result = 0;
    if (write(STDOUT_FILENO, "L", 1) != 1) {
        result = errno == EPIPE ? 41 : 34;
    } else {
        ssize_t bytes = read(STDIN_FILENO, &byte, 1);
        if (bytes == 0) result = 40;
        else if (bytes != 1 || byte != 'K') result = 35;
    }
    if (proc_signal_with_audittoken(&token, SIGKILL) != 0) return 32;
    struct timespec limit = { .tv_sec = 3 };
    if (kevent(queue, NULL, 0, &event, 1, &limit) != 1 ||
        event.filter != EVFILT_PROC || event.ident != (uintptr_t)worker ||
        (event.flags & EV_ERROR) || event.fflags != NOTE_EXIT) return 33;
    return result;
}

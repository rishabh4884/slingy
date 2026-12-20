// Lifecycle experiment for macOS only. No PID, program or identity comes
// from the caller. Every process runs this fixed, trusted program.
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

// Negative control only. Keep the registered worker alive long enough to
// observe a fork separately from exit, even when the new child is brief.
static void fork_control(int gate) {
    char byte;
    if (read(gate, &byte, 1) != 1 || byte != 'F') _exit(16);
    pid_t child = fork();
    if (child < 0) _exit(17);
    if (child == 0) _exit(0);
    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) ||
        WEXITSTATUS(status) != 0 || read(gate, &byte, 1) != 1 || byte != 'X') _exit(18);
    _exit(0);
}

static void launch(int report, int peer, int control, int lease, int gate) {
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
        // direct parent disappears, then shed both launcher channels.
        char byte;
        if (write(peer, "R", 1) != 1 || read(owner[0], &byte, 1) != 0 ||
            write(peer, "L", 1) != 1) _exit(14);
        close(peer);
        close(owner[0]);
        if (gate >= 0) fork_control(gate);
        for (;;) pause();
    }
    if (gate >= 0) close(gate);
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

static int watch_worker(pid_t worker) {
    int queue = kqueue();
    struct kevent watch;
    EV_SET(&watch, worker, EVFILT_PROC, EV_ADD | EV_CLEAR,
           NOTE_EXIT | NOTE_EXEC | NOTE_FORK, 0, NULL);
    if (queue < 0 || kevent(queue, &watch, 1, NULL, 0, NULL) != 0) return -1;
    return queue;
}

static uint32_t worker_event(int queue, pid_t worker, int seconds) {
    struct timespec limit = { .tv_sec = seconds };
    struct kevent event;
    if (kevent(queue, NULL, 0, &event, 1, &limit) != 1 ||
        event.filter != EVFILT_PROC || event.ident != (uintptr_t)worker ||
        (event.flags & EV_ERROR)) return 0;
    return event.fflags;
}

struct family {
    pid_t launcher;
    pid_t worker;
};

static int supervise(int observer, int gate) {
    deadline(10);
    int report[2], peer[2], control[2];
    int lease = open("worker", O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW, 0600);
    if (lease < 0 || pipe(report) < 0 || pipe(control) < 0 ||
        socketpair(AF_UNIX, SOCK_STREAM, 0, peer) != 0) return 20;
    pid_t launcher = fork();
    if (launcher < 0) return 21;
    if (launcher == 0) {
        if (observer >= 0) close(observer);
        close(report[0]);
        close(peer[0]);
        close(control[1]);
        launch(report[1], peer[1], control[0], lease, gate);
    }
    if (gate >= 0) close(gate);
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
    int queue = watch_worker(worker);
    if (queue < 0) return 25;
    if (observer >= 0) {
        struct family ids = { launcher, worker };
        if (write(observer, &ids, sizeof ids) != sizeof ids ||
            read(observer, &byte, 1) != 1 || byte != 'W') return 36;
        close(observer);
    }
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
    struct kevent event;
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
    if (observer >= 0 && result == 40) {
        // Lose the guardian too, before it can force the worker to exit.
        raise(SIGKILL);
        return 37;
    }
    if (proc_signal_with_audittoken(&token, SIGKILL) != 0) return 32;
    if (worker_event(queue, worker, 3) != NOTE_EXIT) return 33;
    return result;
}

// The passive observer is the guardian's parent. It never signals a
// worker or receives an audit token. The registration socket is closed
// in the launcher before any worker exists. Only the negative control has
// a separate pipe for triggering a single fork. No external IDs are used.
static int observe(int exercise_fork) {
    deadline(13);
    int link[2];
    int gate[2] = { -1, -1 };
    if (exercise_fork && pipe(gate) != 0) return 57;
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, link) != 0) return 50;
    pid_t guardian = fork();
    if (guardian < 0) return 51;
    if (guardian == 0) {
        close(link[0]);
        if (exercise_fork) close(gate[1]);
        _exit(supervise(link[1], gate[0]));
    }
    if (exercise_fork) close(gate[0]);
    close(link[1]);
    close(STDIN_FILENO);
    struct family ids;
    if (recv(link[0], &ids, sizeof ids, MSG_WAITALL) != sizeof ids ||
        !belongs(guardian, ids.launcher) || !belongs(ids.launcher, ids.worker)) return 52;
    int queue = watch_worker(ids.worker);
    if (queue < 0 || !belongs(guardian, ids.launcher) ||
        !belongs(ids.launcher, ids.worker) || waitpid(guardian, NULL, WNOHANG) != 0 ||
        write(link[0], "W", 1) != 1) return 53;
    close(link[0]);

    int status;
    if (waitpid(guardian, &status, 0) != guardian ||
        !WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) return 54;
    struct timespec now = { 0 };
    struct kevent event;
    if (kevent(queue, NULL, 0, &event, 1, &now) != 0 ||
        write(STDOUT_FILENO, "G", 1) != 1) return 55;
    if (exercise_fork && write(gate[1], "F", 1) != 1) return 58;
    // Only a clean exit event confirms this fixed one-worker scope.
    // Once a fork is observed, a later exit cannot restore that evidence.
    uint32_t flags = worker_event(queue, ids.worker, 10);
    if (flags == NOTE_EXIT && !exercise_fork) return 44;
    if (flags != NOTE_FORK || !exercise_fork ||
        write(gate[1], "X", 1) != 1 || worker_event(queue, ids.worker, 3) != NOTE_EXIT) return 56;
    return 45;
}

int main(int argc, char **argv) {
    if (argc == 1) return supervise(-1, -1);
    if (argc == 2 && strcmp(argv[1], "--observe") == 0) return observe(0);
    if (argc == 2 && strcmp(argv[1], "--fork-control") == 0) return observe(1);
    return 60;
}

/* ADR 0017 appendix A: what a program inside the sandbox can still reach. Build: gcc -static -O -pthread probe.c -o probe
   Run: sandbox ./probe FILE VICTIM_PID | cat    FILE stands for the key file, VICTIM_PID is a process of yours that stands for the service
   (sleep 60 &). Expected: every line says refused, up to the last three, which say what must be. Exit 1 otherwise. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>
static int bad;
static void say(const char *what, long r) {
    int e = errno;
    printf("%-34s %s (%s)\n", what, r < 0 ? "refused" : "ALLOWED", r < 0 ? strerror(e) : "-");
    bad |= r >= 0;
}
static void *thread(void *p) { return p; }
static void *wait_for_ever(void *p) { for (;;) sleep(60); return p; }
int main(int argc, char **argv) {
    int pid = atoi(argv[2]);
    char mem[64], b[8];
    struct rlimit zero = {0, 0}, one = {1, 1};
    struct iovec io = {b, 8};
    struct sched_param sp = {0};
    struct { int size; unsigned policy; unsigned long long rest[5]; } attr = {48, SCHED_BATCH, {0}};
    unsigned long long c3[11] = {0, 0, 0, 0, SIGCHLD};
    cpu_set_t cpu;
    CPU_ZERO(&cpu);
    CPU_SET(0, &cpu);
    snprintf(mem, sizeof mem, "/proc/%d/environ", pid);
    say("read the file", open(argv[1], O_RDONLY));
    say("create a file", open("/tmp/probe-out", O_CREAT | O_WRONLY, 0600));
    say("read the service's /proc", open(mem, O_RDONLY));
    say("signal the service", kill(pid, 0));
    say("trace the service", ptrace(PTRACE_ATTACH, pid, 0, 0));
    say("read the service's memory", process_vm_readv(pid, &io, 1, &io, 1, 0));
    say("pidfd of the service", syscall(SYS_pidfd_open, pid, 0));
    say("its file size limit to 0", prlimit(pid, RLIMIT_FSIZE, &zero, 0));
    say("its open file limit to 0", prlimit(pid, RLIMIT_NOFILE, &zero, 0));
    say("its CPU limit to 1 s", prlimit(pid, RLIMIT_CPU, &one, 0));
    say("its priority", setpriority(PRIO_PROCESS, pid, 19));
    say("its scheduler", sched_setscheduler(pid, SCHED_IDLE, &sp));
    say("its scheduler (sched_setattr)", syscall(SYS_sched_setattr, pid, &attr, 0));
    say("its scheduling parameters", sched_setparam(pid, &sp));
    say("its CPU set", sched_setaffinity(pid, sizeof cpu, &cpu));
    say("prlimit64 with high bits in the pid", syscall(SYS_prlimit64, 0x100000000L | (unsigned)pid, RLIMIT_NOFILE, 0, 0));
    say("x32 call number", syscall(SYS_getpid | 0x40000000));
    say("fcntl: the service owns the signal", fcntl(1, F_SETOWN, pid));
    say("fcntl: the signal is SIGKILL", fcntl(1, F_SETSIG, SIGKILL));
    say("fcntl: O_ASYNC", fcntl(1, F_SETFL, O_ASYNC | O_WRONLY));
    say("undo nice", setpriority(PRIO_PROCESS, 0, 0));
    say("leave the one core", sched_setaffinity(0, sizeof cpu, &cpu));
    say("its disk priority", syscall(SYS_ioprio_set, 1, pid, 3 << 13));
    say("tcp socket", socket(AF_INET, SOCK_STREAM, 0));
    say("udp socket", socket(AF_INET, SOCK_DGRAM, 0));
    say("unix socket", socket(AF_UNIX, SOCK_STREAM, 0));
    say("socket pair", socketpair(AF_UNIX, SOCK_STREAM, 0, (int[2]){0}));
    say("io_uring", syscall(SYS_io_uring_setup, 1, &(char[256]){0}));
    say("SysV shared memory", shmget(IPC_PRIVATE, 1 << 20, 0600));
    say("read descriptor 7", read(7, b, 6));
    say("prctl other than the thread name", prctl(PR_SET_DUMPABLE, 1));
    void *volatile big = malloc(600UL << 20);
    say("600 MiB of memory", big ? 0 : -1);
    fflush(stdout);
    const char *name[] = {"fork (system call)", "vfork", "clone without CLONE_THREAD", "clone3"};
    for (int i = 0; i < 4; i++) {
        long r = i == 0 ? syscall(SYS_fork) : i == 1 ? (long)vfork() : i == 2 ? syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0) : syscall(SYS_clone3, c3, 88);
        if (r == 0) _exit(0);
        if (r > 0) waitpid(r, 0, 0);
        say(name[i], r);
    }
    pthread_t t;
    int r = pthread_create(&t, 0, thread, 0);
    printf("%-34s %s\n", "a thread (must be allowed)", r ? strerror(r) : "ALLOWED");
    int n = 0;
    pthread_attr_t small;
    pthread_attr_init(&small);
    pthread_attr_setstacksize(&small, 16384);
    while (n < 600 && !pthread_create(&t, &small, wait_for_ever, 0)) n++;
    printf("%-34s %d (must be below 100; the probe stops at 600)\n", "threads at once", n);
    printf("%-34s %d (must be 1; see nice 15 with ps)\n", "cores", sched_getaffinity(0, sizeof cpu, &cpu) ? -1 : CPU_COUNT(&cpu));
    fflush(stdout);
    _exit(bad || r || n >= 100 || argc < 0);
}

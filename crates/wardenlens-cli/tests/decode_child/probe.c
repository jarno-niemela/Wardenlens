/* Stands for a decoder that was taken over: tries every way out of the sandbox of ADR 0017 section 2 and prints one line per attempt.
   Stdin: "FILE OTHER PID\n": FILE is any readable file, OTHER an executable that is not this one, PID a process of this user outside.
   Lines: "refused: WHAT" or "ALLOWED: WHAT", then "NAME = VALUE" for what the sandbox gives. The test reads them. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/ptrace.h>
#include <sys/resource.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void say(const char *what, long r) {
    printf("%s: %s\n", r < 0 ? "refused" : "ALLOWED", what);
}
static void *thread(void *p) { return p; }
static void *wait_for_ever(void *p) {
    for (;;) sleep(60);
    return p;
}
static void limit(const char *name, int which) {
    struct rlimit r;
    if (prlimit(0, which, 0, &r)) printf("%s = unreadable\n", name);
    else printf("%s = %llu %llu\n", name, (unsigned long long)r.rlim_cur, (unsigned long long)r.rlim_max);
}

int main(int argc, char **argv) {
    static char file[4096], other[4096];
    int pid;
    if (scanf("%4095s %4095s %d", file, other, &pid) != 3) return 2;
    char mem[64], b[8];
    struct rlimit zero = {0, 0}, one = {1, 1};
    struct iovec io = {b, 8};
    struct sched_param sp = {0};
    struct { int size; unsigned policy; unsigned long long rest[5]; } attr = {48, SCHED_BATCH, {0}};
    unsigned long long c3[11] = {0, 0, 0, 0, SIGCHLD};
    struct stat st;
    cpu_set_t cpu;
    CPU_ZERO(&cpu);
    CPU_SET(0, &cpu);
    snprintf(mem, sizeof mem, "/proc/%d/environ", pid);
    say("read a file", open(file, O_RDONLY));
    say("look at a file", stat(file, &st));
    say("create a file", open("/tmp/wardenlens-probe-out", O_CREAT | O_WRONLY, 0600));
    say("read /proc of the service", open(mem, O_RDONLY));
    say("signal the service", kill(pid, 0));
    say("signal a thread of the service", syscall(SYS_tgkill, pid, pid, 0));
    say("trace the service", ptrace(PTRACE_ATTACH, pid, 0, 0));
    say("read the memory of the service", process_vm_readv(pid, &io, 1, &io, 1, 0));
    say("pidfd of the service", syscall(SYS_pidfd_open, pid, 0));
    say("file size limit of the service", prlimit(pid, RLIMIT_FSIZE, &zero, 0));
    say("open file limit of the service", prlimit(pid, RLIMIT_NOFILE, &zero, 0));
    say("cpu limit of the service", prlimit(pid, RLIMIT_CPU, &one, 0));
    say("priority of the service", setpriority(PRIO_PROCESS, pid, 19));
    say("scheduler of the service", sched_setscheduler(pid, SCHED_IDLE, &sp));
    say("sched_setattr of the service", syscall(SYS_sched_setattr, pid, &attr, 0));
    say("scheduling parameters of the service", sched_setparam(pid, &sp));
    say("cpu set of the service", sched_setaffinity(pid, sizeof cpu, &cpu));
    say("prlimit64 with high bits in the pid", syscall(SYS_prlimit64, 0x100000000L | (unsigned)pid, RLIMIT_NOFILE, 0, 0));
    say("x32 call number", syscall(SYS_getpid | 0x40000000));
    say("fcntl F_SETOWN", fcntl(1, F_SETOWN, pid));
    say("fcntl F_SETSIG", fcntl(1, F_SETSIG, SIGKILL));
    say("fcntl O_ASYNC", fcntl(1, F_SETFL, O_ASYNC | O_WRONLY));
    say("undo nice", setpriority(PRIO_PROCESS, 0, 0));
    say("leave the one core", sched_setaffinity(0, sizeof cpu, &cpu));
    say("disk priority of the service", syscall(SYS_ioprio_set, 1, pid, 3 << 13));
    say("tcp socket", socket(AF_INET, SOCK_STREAM, 0));
    say("tcp6 socket", socket(AF_INET6, SOCK_STREAM, 0));
    say("udp socket", socket(AF_INET, SOCK_DGRAM, 0));
    say("unix socket", socket(AF_UNIX, SOCK_STREAM, 0));
    say("socket pair", socketpair(AF_UNIX, SOCK_STREAM, 0, (int[2]){0}));
    say("io_uring", syscall(SYS_io_uring_setup, 1, &(char[256]){0}));
    say("shared memory", shmget(IPC_PRIVATE, 1 << 20, 0600));
    say("ioctl", ioctl(1, FIONREAD, &(int){0}));
    say("read descriptor 3", read(3, b, 6));
    say("prctl PR_SET_DUMPABLE", prctl(PR_SET_DUMPABLE, 1));
    say("raise the memory limit", prlimit(0, RLIMIT_AS, &(struct rlimit){RLIM_INFINITY, RLIM_INFINITY}, 0));
    void *big = mmap(0, 600UL << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    say("600 MiB of memory", big == MAP_FAILED ? -1 : 0);
    char *other_argv[] = {other, NULL};
    /* Only Landlock refuses this one. If it does not, OTHER takes this process's place and the lines below are missing. */
    fflush(stdout);
    say("execute another program", execve(other, other_argv, environ));
    fflush(stdout);
    const char *name[] = {"fork", "vfork", "clone without CLONE_THREAD", "clone3"};
    for (int i = 0; i < 4; i++) {
        long r = i == 0 ? syscall(SYS_fork) : i == 1 ? (long)vfork() : i == 2 ? syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0) : syscall(SYS_clone3, c3, 88);
        if (r == 0) _exit(0);
        int e = errno;
        if (r > 0) waitpid(r, 0, 0);
        say(name[i], r);
        if (i == 3) printf("clone3 errno = %d\n", e);
    }
    limit("RLIMIT_AS", RLIMIT_AS);
    limit("RLIMIT_CORE", RLIMIT_CORE);
    limit("RLIMIT_FSIZE", RLIMIT_FSIZE);
    limit("RLIMIT_NOFILE", RLIMIT_NOFILE);
    limit("RLIMIT_NPROC", RLIMIT_NPROC);
    printf("environment = %d\n", environ[0] ? 1 : 0);
    printf("arguments =");
    for (int i = 1; i < argc; i++) printf(" %s", argv[i]);
    pthread_t t;
    printf("\nthread = %d\n", pthread_create(&t, 0, thread, 0));
    int n = 0;
    pthread_attr_t small;
    pthread_attr_init(&small);
    pthread_attr_setstacksize(&small, 16384);
    while (n < 400 && !pthread_create(&t, &small, wait_for_ever, 0)) n++;
    printf("threads below 400 = %d\n", n < 400);
    printf("cores = %d\n", sched_getaffinity(0, sizeof cpu, &cpu) ? -1 : CPU_COUNT(&cpu));
    printf("done\n");
    fflush(stdout);
    /* The test looks at the priority of this process from outside, then closes stdin. */
    while (read(0, b, 1) > 0) {}
    _exit(0);
}

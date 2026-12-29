/* Runs in the place of the decoder: every system call number, and every value of the arguments that the filter looks at.
   Prints "ALLOWED ..." for each that is not refused by the filter, then "ready". After one byte on stdin it enters the kernel through the
   32-bit gate, where the numbers mean other calls; it must not survive that. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>

/* ADR 0017 section 2, by name and not copied from the filter: 26 free calls and 5 with a condition. */
static const long listed[] = {
    SYS_read, SYS_write, SYS_close, SYS_mmap, SYS_mprotect, SYS_munmap, SYS_brk, SYS_rt_sigaction, SYS_rt_sigprocmask, SYS_madvise, SYS_dup,
    SYS_execve, SYS_exit, SYS_getrusage, SYS_arch_prctl, SYS_futex, SYS_sched_getaffinity, SYS_set_tid_address, SYS_exit_group,
    SYS_set_robust_list, SYS_getrandom, SYS_rseq, SYS_rt_sigreturn, SYS_mremap, SYS_restart_syscall, SYS_clock_gettime,
    SYS_clone, SYS_fcntl, SYS_prctl, SYS_prlimit64, SYS_clone3};

static int is_listed(long n) {
    for (unsigned i = 0; i < sizeof listed / sizeof *listed; i++)
        if (listed[i] == n) return 1;
    return 0;
}
static long tried;
static void refused(const char *what, long value, long r) {
    tried++;
    if (r != -1 || errno != EPERM) printf("ALLOWED %s %lx: %ld errno %d\n", what, value, r, errno);
}

int main(void) {
    for (long n = 0; n < 1024; n++)
        /* uretprobe and uprobe: Linux lets them past every filter, and ends a process that calls them from anywhere but its own trampoline. */
        if (!is_listed(n) && n != 335 && n != 336) refused("call", n, syscall(n, -1L, -1L, -1L, -1L, -1L, -1L));
    for (long n = 0; n < 1024; n++) refused("x32 call", n, syscall(n | 0x40000000L, -1L, -1L, -1L, -1L, -1L, -1L));
    for (long c = 0; c < 2048; c++)
        if (c != 1 && c != 2) {
            refused("fcntl", c, syscall(SYS_fcntl, 1, c, 0L));
            refused("fcntl with high bits", c, syscall(SYS_fcntl, 1, c | (1L << 32), 0L));
        }
    for (long o = 0; o < 4096; o++)
        if (o != 15) refused("prctl", o, syscall(SYS_prctl, o, 0L, 0L, 0L, 0L));
    refused("prctl ptracer", 0x59616d61, syscall(SYS_prctl, 0x59616d61L, -1L, 0L, 0L, 0L));
    for (int bit = 0; bit < 64; bit++)
        if (bit != 16) refused("clone", 1L << bit, syscall(SYS_clone, 1L << bit, 0L, 0L, 0L, 0L));
    for (int bit = 0; bit < 32; bit++) refused("prlimit64 of", 1L << bit, syscall(SYS_prlimit64, 1L << bit, 7L, 0L, 0L));
    printf("tried %ld\nready\n", tried);
    fflush(stdout);
    char b;
    if (read(0, &b, 1) != 1) return 1;
    long r;
    __asm__ volatile("int $0x80" : "=a"(r) : "a"(20L) : "memory", "r8", "r9", "r10", "r11");
    printf("ALLOWED 32-bit getpid: %ld\n", r);
    return 0;
}

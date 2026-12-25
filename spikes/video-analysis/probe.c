/* ADR 0017 appendix A: what a program inside the sandbox can still reach. Build: gcc -static -O probe.c -o probe
   Run: sandbox ./probe FILE PARENT_PID    (FILE stands for the key file; expected: every line says refused) */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/socket.h>
static void say(const char *what, long r) { printf("%-22s %s (%s)\n", what, r < 0 ? "refused" : "ALLOWED", r < 0 ? strerror(errno) : "-"); }
int main(int argc, char **argv) {
    int pid = atoi(argv[2]);
    char mem[64];
    snprintf(mem, sizeof mem, "/proc/%d/environ", pid);
    say("read the file", open(argv[1], O_RDONLY));
    say("create a file", open("/tmp/probe-out", O_CREAT | O_WRONLY, 0600));
    say("read parent /proc", open(mem, O_RDONLY));
    say("signal the parent", kill(pid, 0));
    say("trace the parent", ptrace(PTRACE_ATTACH, pid, 0, 0));
    say("udp socket", socket(AF_INET, SOCK_DGRAM, 0));
    say("unix socket", socket(AF_UNIX, SOCK_STREAM, 0));
    void *volatile big = malloc(600UL << 20);
    say("600 MiB of memory", big ? 0 : -1);
    return argc < 0;
}

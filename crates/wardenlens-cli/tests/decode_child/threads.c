/* A decoder that starts ten threads after its first input, as ffmpeg does. Prints "r" when it runs, then "ok" or "no". */
#include <pthread.h>
#include <semaphore.h>
#include <unistd.h>

static sem_t never;

static void *wait_for_ever(void *p) {
    for (;;) sem_wait(&never);
    return p;
}
int main(void) {
    char b;
    pthread_t t;
    if (write(1, "r", 1) != 1 || read(0, &b, 1) != 1) return 1;
    int bad = 0;
    for (int i = 0; i < 10; i++) bad |= pthread_create(&t, 0, wait_for_ever, 0);
    if (write(1, bad ? "no" : "ok", 2) != 2) return 1;
    while (read(0, &b, 1) > 0) {}
    _exit(0);
}

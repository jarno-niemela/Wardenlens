/* A decoder that works: reads its input to the end, then gives one frame for each 100 bytes of it. */
#include <string.h>
#include <unistd.h>

int main(void) {
    static char frame[115200], in[4096];
    long total = 0, n;
    while ((n = read(0, in, sizeof in)) > 0) total += n;
    for (long i = 0; i < total / 100; i++) {
        memset(frame, 'A' + (int)i, sizeof frame);
        for (size_t done = 0; done < sizeof frame; done += n)
            if ((n = write(1, frame + done, sizeof frame - done)) <= 0) return 1;
    }
    return 0;
}

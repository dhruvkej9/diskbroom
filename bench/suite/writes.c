// What a watcher costs programs that write: N small writes to one file, then N files made and deleted.
// cc -O2 writes.c -o writes && ./writes DIR N
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e6 + t.tv_nsec / 1e3; }

int main(int c, char **v) {
    if (c < 3 || chdir(v[1])) return 1;
    int n = atoi(v[2]);
    char b[100] = {0}, name[32];
    int f = open("writes.tmp", O_CREAT | O_TRUNC | O_WRONLY, 0600);
    double t = now();
    for (int i = 0; i < n; i++) if (write(f, b, sizeof b) < 0) return 1;
    printf("write %.2f us  ", (now() - t) / n);
    close(f); unlink("writes.tmp");
    t = now();
    for (int i = 0; i < n / 10; i++) {
        snprintf(name, sizeof name, "w%d.tmp", i);
        f = open(name, O_CREAT | O_WRONLY, 0600);
        if (write(f, b, sizeof b) < 0) return 1;
        close(f); unlink(name);
    }
    printf("make+write+delete %.2f us\n", (now() - t) / (n / 10));
}

// launch RUNS STDIN_FILE COMMAND...   runs COMMAND, output thrown away, and prints one line of numbers.
// p50/p95/p99 of wall time, median CPU, peak memory of the program itself (own) and of its largest process (any).
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
static int up(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return x < y ? -1 : x > y; }
static double ms(struct timespec a, struct timespec b) { return (b.tv_sec - a.tv_sec) * 1e3 + (b.tv_nsec - a.tv_nsec) / 1e6; }
static double tv(struct timeval t) { return t.tv_sec * 1e3 + t.tv_usec / 1e3; }
static pid_t start(char **v, int out) {
  pid_t p = fork();
  if (p) return p;
  dup2(open(v[2], O_RDONLY), 0);
  dup2(out, 1), dup2(out, 2);
  execvp(v[3], v + 3);
  _exit(127);
}
static double own_peak(char **v, int out) {  // looks every 1 ms, in a run of its own because looking costs time
  pid_t p = start(v, out);
  char path[64], line[256];
  double best = 0;
  sprintf(path, "/proc/%d/status", p);
  while (waitpid(p, 0, WNOHANG) == 0) {
    FILE *f = fopen(path, "r");
    long k = 0; int me = 0;
    while (f && fgets(line, sizeof line, f)) { if (!strncmp(line, "Name:", 5)) me = !strstr(line, "launch"); sscanf(line, "VmHWM: %ld", &k); }
    if (f) fclose(f);
    if (me && k > best) best = k;
    usleep(1000);
  }
  return best / 1024;
}
int main(int c, char **v) {
  if (c < 4) return 2;
  int n = atoi(v[1]), out = open("/dev/null", O_WRONLY), bad = 0;
  double w[n], u[n], any = 0; long flt = 0, sw = 0;
  for (int i = -1; i < n; i++) {  // the first run warms up
    struct timespec a, b; struct rusage r; int st;
    clock_gettime(CLOCK_MONOTONIC, &a);
    pid_t p = start(v, out);
    wait4(p, &st, 0, &r);
    clock_gettime(CLOCK_MONOTONIC, &b);
    if (i < 0) continue;
    bad += st != 0;
    w[i] = ms(a, b), u[i] = tv(r.ru_utime) + tv(r.ru_stime);
    if (r.ru_maxrss / 1024. > any) any = r.ru_maxrss / 1024.;
    flt = r.ru_minflt, sw = r.ru_nvcsw + r.ru_nivcsw;
  }
  double own = own_peak(v, out);
  qsort(w, n, sizeof *w, up), qsort(u, n, sizeof *u, up);
  printf("p50 %8.1f  p95 %8.1f  p99 %8.1f  best %8.1f  cpu %8.1f ms  own %6.1f  any %6.1f MB  faults %6ld  switches %5ld%s\n",
         w[n / 2], w[(int)(n * .95)], w[(int)(n * .99)], w[0], u[n / 2], own, any, flt, sw, bad ? "  FAILED" : "");
}

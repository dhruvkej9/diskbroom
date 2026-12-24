// launch RUNS STDIN_FILE COMMAND...   runs COMMAND, output thrown away, and prints one line of numbers.
// p50/p95/p99 of wall time, median CPU, page faults and context switches,
// peak memory of the program itself (own) and of its largest process (any).
// launch once|peak STDIN_FILE COMMAND...   runs COMMAND one time and keeps its output. The last line on stderr is
// wall ms, CPU ms, page faults, context switches, largest process in KB, own peak in KB (only with peak), exit status.
// This program stays small, because the peak memory of a child is never less than that of the process it starts from.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
struct run { double wall, cpu, faults, switches; long any, own; int status; };
static int up(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return x < y ? -1 : x > y; }
static double ms(struct timespec a, struct timespec b) { return (b.tv_sec - a.tv_sec) * 1e3 + (b.tv_nsec - a.tv_nsec) / 1e6; }
static double tv(struct timeval t) { return t.tv_sec * 1e3 + t.tv_usec / 1e3; }
// Looking at the memory every 1 ms costs time, so only runs that are not timed do it.
static struct run once(char **v, int out, int look) {
  struct timespec a, b; struct rusage r; struct run x = {0}; char path[64], line[256];
  clock_gettime(CLOCK_MONOTONIC, &a);
  pid_t p = fork();
  if (p == 0) {
    int in = open(v[2], O_RDONLY);
    if (in < 0 || dup2(in, 0) < 0) _exit(126);
    if (out >= 0) dup2(out, 1), dup2(out, 2);
    execvp(v[3], v + 3);
    _exit(127);
  }
  if (p < 0) exit(1);
  snprintf(path, sizeof path, "/proc/%d/status", p);
  while (wait4(p, &x.status, look ? WNOHANG : 0, &r) == 0) {
    FILE *f = fopen(path, "r");
    long k = 0; int me = 0;
    while (f && fgets(line, sizeof line, f)) { if (!strncmp(line, "Name:", 5)) me = !strstr(line, "launch"); sscanf(line, "VmHWM: %ld", &k); }
    if (f) fclose(f);
    if (me && k > x.own) x.own = k;
    usleep(1000);
  }
  clock_gettime(CLOCK_MONOTONIC, &b);
  x.wall = ms(a, b), x.cpu = tv(r.ru_utime) + tv(r.ru_stime), x.any = r.ru_maxrss;
  x.faults = r.ru_minflt + r.ru_majflt, x.switches = r.ru_nvcsw + r.ru_nivcsw;
  return x;
}
int main(int c, char **v) {
  if (c < 4) return 2;
  int look = !strcmp(v[1], "peak");
  if (look || !strcmp(v[1], "once")) {
    struct run x = once(v, -1, look);
    fprintf(stderr, "\n%.3f %.3f %.0f %.0f %ld %ld %d\n", x.wall, x.cpu, x.faults, x.switches, x.any, x.own,
            WIFEXITED(x.status) ? WEXITSTATUS(x.status) : 128 + WTERMSIG(x.status));
    return 0;
  }
  int n = atoi(v[1]), out = open("/dev/null", O_WRONLY);
  if (n < 1) return 2;
  double w[n], u[n], flt[n], sw[n]; long any = 0;
  struct run warm = once(v, out, 1);
  int bad = warm.status != 0;
  for (int i = 0; i < n && !bad; i++) {
    struct run x = once(v, out, 0);
    bad = x.status != 0;
    w[i] = x.wall, u[i] = x.cpu, flt[i] = x.faults, sw[i] = x.switches;
    if (x.any > any) any = x.any;
  }
  if (bad) return puts("FAILED"), 1;
  qsort(w, n, sizeof *w, up), qsort(u, n, sizeof *u, up), qsort(flt, n, sizeof *flt, up), qsort(sw, n, sizeof *sw, up);
  printf("p50 %8.1f  p95 %8.1f  p99 %8.1f  best %8.1f  cpu %8.1f ms  own %6.1f  any %6.1f MB  faults %6.0f  switches %5.0f\n",
         w[n / 2], w[(int)(n * .95)], w[(int)(n * .99)], w[0], u[n / 2], warm.own / 1024., any / 1024., flt[n / 2], sw[n / 2]);
}

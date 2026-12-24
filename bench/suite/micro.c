// micro MODE DIR N : lists DIR (one level) and asks for every entry. Prints the best of N.
// d=names only  s=fstatat sorted by inode  n=fstatat unsorted  x=statx, few fields  u=io_uring statx in batches of 256
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/io_uring.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#define Q 256
typedef struct { unsigned long i; char *n; } E;
static int cmp(const void *a, const void *b) { unsigned long x = ((E *)a)->i, y = ((E *)b)->i; return x < y ? -1 : x > y; }
static double now(int k) { struct timespec t; clock_gettime(k, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static char b[65536];
static E e[65536 / 19];
static struct statx sx[Q];
int main(int argc, char **v) {
  int N = atoi(v[3]), r = -1;
  char m = *v[1];
  double bw = 1e9, bc = 1e9;
  long files = 0;
  unsigned *st = 0, *sm = 0, *sa = 0, *ch = 0, *ct = 0;
  struct io_uring_sqe *sq = 0;
  if (m == 'u') {
    struct io_uring_params p = {0};
    r = syscall(SYS_io_uring_setup, Q, &p);
    if (r < 0) { puts("u io_uring not allowed"); return 1; }
    size_t a1 = p.sq_off.array + p.sq_entries * 4, a2 = p.cq_off.cqes + p.cq_entries * 16;
    char *a = mmap(0, a1 > a2 ? a1 : a2, 3, MAP_SHARED | MAP_POPULATE, r, 0);
    st = (void *)(a + p.sq_off.tail); sm = (void *)(a + p.sq_off.ring_mask); sa = (void *)(a + p.sq_off.array);
    ch = (void *)(a + p.cq_off.head); ct = (void *)(a + p.cq_off.tail);
    sq = mmap(0, p.sq_entries * 64, 3, MAP_SHARED | MAP_POPULATE, r, IORING_OFF_SQES);
  }
  for (int k = 0; k < N; k++) {
    double w = now(CLOCK_MONOTONIC), u = now(CLOCK_PROCESS_CPUTIME_ID);
    files = 0;
    int d = open(v[2], O_RDONLY | O_DIRECTORY);
    long l;
    while ((l = syscall(SYS_getdents64, d, b, sizeof b)) > 0) {
      int q = 0;
      for (long o = 0; o < l;) { char *x = b + o; e[q].i = *(unsigned long *)x; e[q++].n = x + 19; o += *(unsigned short *)(x + 16); }
      files += q;
      if (m == 's' || m == 'u') qsort(e, q, sizeof(E), cmp);
      struct stat z;
      if (m == 's' || m == 'n') for (int i = 0; i < q; i++) fstatat(d, e[i].n, &z, AT_SYMLINK_NOFOLLOW);
      if (m == 'x') for (int i = 0; i < q; i++) statx(d, e[i].n, AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC, STATX_BLOCKS | STATX_MTIME | STATX_INO | STATX_NLINK | STATX_TYPE, sx);
      if (m == 'u') for (int i = 0; i < q;) {
        int g = q - i < Q ? q - i : Q;
        unsigned t = *st;
        for (int j = 0; j < g; j++, t++) {
          struct io_uring_sqe *s = &sq[t & *sm];
          memset(s, 0, 64);
          s->opcode = IORING_OP_STATX; s->fd = d; s->addr = (long)e[i + j].n; s->len = STATX_BASIC_STATS; s->off = (long)&sx[j]; s->statx_flags = AT_SYMLINK_NOFOLLOW;
          sa[t & *sm] = t & *sm;
        }
        __atomic_store_n(st, t, __ATOMIC_RELEASE);
        syscall(SYS_io_uring_enter, r, g, g, IORING_ENTER_GETEVENTS, 0, 0);
        __atomic_store_n(ch, __atomic_load_n(ct, __ATOMIC_ACQUIRE), __ATOMIC_RELEASE);
        i += g;
      }
    }
    close(d);
    w = now(CLOCK_MONOTONIC) - w; u = now(CLOCK_PROCESS_CPUTIME_ID) - u;
    if (w < bw) bw = w;
    if (u < bc) bc = u;
  }
  printf("%c files %ld  wall %.1f  cpu %.1f ms\n", m, files, bw, bc);
}

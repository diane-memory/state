/* LD_PRELOAD: shifts the wall clock of a process by the milliseconds written in $EDGES_CLOCK. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
int clock_gettime(clockid_t id, struct timespec *ts) {
  static int (*real)(clockid_t, struct timespec *);
  static __thread long long off, at;
  if (!real) real = dlsym(RTLD_NEXT, "clock_gettime");
  int r = real(id, ts);
  if (id != CLOCK_REALTIME || r) return r;
  struct timespec m;
  real(CLOCK_MONOTONIC, &m);
  long long now = m.tv_sec * 1000LL + m.tv_nsec / 1000000;
  if (!at || now - at > 20) {
    at = now;
    const char *p = getenv("EDGES_CLOCK");
    int f = p ? open(p, O_RDONLY) : -1;
    if (f >= 0) { char b[32] = {0}; if (read(f, b, 31) > 0) off = atoll(b); close(f); }
  }
  long long ns = ts->tv_nsec + (off % 1000) * 1000000;
  ts->tv_sec += off / 1000 + (ns >= 1000000000) - (ns < 0);
  ts->tv_nsec = ns >= 1000000000 ? ns - 1000000000 : ns < 0 ? ns + 1000000000 : ns;
  return 0;
}

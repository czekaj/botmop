/* Shows Botmop and its Git commands a later time, so sample files made a
 * moment ago read as days old. Loaded with LD_PRELOAD.
 *
 * It can also make each look at a file take DEMO_DISK microseconds, and each
 * look at an open one four times that. A container has files at hand much
 * sooner than a Mac with its security checks. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>

static long later(void) {
  const char *seconds = getenv("DEMO_LATER");
  return seconds ? atol(seconds) : 0;
}
int clock_gettime(clockid_t id, struct timespec *at) {
  static int (*real)(clockid_t, struct timespec *);
  if (!real) real = dlsym(RTLD_NEXT, "clock_gettime");
  int result = real(id, at);
  if (result == 0 && id == CLOCK_REALTIME) at->tv_sec += later();
  return result;
}
int gettimeofday(struct timeval *restrict at, void *restrict zone) {
  static int (*real)(struct timeval *, void *);
  if (!real) real = dlsym(RTLD_NEXT, "gettimeofday");
  int result = real(at, zone);
  if (result == 0 && at) at->tv_sec += later();
  return result;
}
time_t time(time_t *out) {
  static time_t (*real)(time_t *);
  if (!real) real = dlsym(RTLD_NEXT, "time");
  time_t at = real(0) + later();
  if (out) *out = at;
  return at;
}

static void take(long microseconds) {
  static int (*real)(clockid_t, struct timespec *);
  if (!real) real = dlsym(RTLD_NEXT, "clock_gettime");
  struct timespec from, now;
  real(CLOCK_MONOTONIC, &from);
  do {
    real(CLOCK_MONOTONIC, &now);
  } while ((now.tv_sec - from.tv_sec) * 1000000 + (now.tv_nsec - from.tv_nsec) / 1000 < microseconds);
}
int statx(int dir, const char *restrict path, int flags, unsigned mask, struct statx *restrict out) {
  static int (*real)(int, const char *, int, unsigned, struct statx *);
  static long cost = -1;
  if (!real) real = dlsym(RTLD_NEXT, "statx");
  if (cost < 0) cost = getenv("DEMO_DISK") ? atol(getenv("DEMO_DISK")) : 0;
  if (cost) take(flags & AT_EMPTY_PATH ? 4 * cost : cost);
  return real(dir, path, flags, mask, out);
}

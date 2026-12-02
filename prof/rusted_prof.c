// rusted_prof: a tiny in-process CPU sampling profiler, injected with LD_PRELOAD.
//
// * every thread gets a CLOCK_THREAD_CPUTIME_ID timer delivering SIGPROF to that thread, so samples
//   are attributed to the threads that actually burn CPU
// * the handler unwinds with glibc's backtrace() (uses .eh_frame, no frame pointers needed) and appends
//   the raw return addresses to a lock-free buffer
// * on exit -- or on SIGUSR1, for a snapshot of a long-running program -- the buffer and the memory map
//   are written to $RUSTED_PROF_OUT; the IDE symbolizes the addresses itself
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define MAX_DEPTH 160
static uint64_t *words;
static size_t cap_words;
static _Atomic size_t pos;
static _Atomic int running;
static long interval_ns = 1000000000L / 997;
static const char *out_path;

static pid_t gettid_(void) { return (pid_t)syscall(SYS_gettid); }

static void on_prof(int sig, siginfo_t *si, void *uc) {
    (void)sig; (void)si; (void)uc;
    if (!atomic_load_explicit(&running, memory_order_relaxed)) return;
    int saved = errno;
    void *buf[MAX_DEPTH + 2];
    int n = backtrace(buf, MAX_DEPTH + 2);
    int skip = 2;                       // the handler itself and the signal trampoline
    if (n > skip) {
        size_t cnt = (size_t)(n - skip);
        size_t at = atomic_fetch_add_explicit(&pos, cnt + 1, memory_order_relaxed);
        if (at + cnt + 1 <= cap_words) {
            for (size_t i = 0; i < cnt; i++) words[at + 1 + i] = (uint64_t)(uintptr_t)buf[skip + i];
            // header last: thread id and frame count; a zero header marks an unfinished record
            __atomic_store_n(&words[at], ((uint64_t)(uint32_t)gettid_() << 16) | cnt, __ATOMIC_RELEASE);
        }
    }
    errno = saved;
}

static void start_thread_timer(timer_t *out) {
    struct sigevent sev;
    memset(&sev, 0, sizeof sev);
    sev.sigev_notify = SIGEV_THREAD_ID;
    sev.sigev_signo = SIGPROF;
    sev._sigev_un._tid = gettid_();
    timer_t t;
    if (timer_create(CLOCK_THREAD_CPUTIME_ID, &sev, &t) != 0) return;
    struct itimerspec its;
    its.it_interval.tv_sec = 0;
    its.it_interval.tv_nsec = interval_ns;
    its.it_value = its.it_interval;
    timer_settime(t, 0, &its, NULL);
    if (out) *out = t;
}

static void write_profile(void) {
    if (!out_path || !words) return;
    char tmp[4096];
    snprintf(tmp, sizeof tmp, "%s.tmp", out_path);
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    fprintf(f, "HZ %ld\n", 1000000000L / interval_ns);
    FILE *m = fopen("/proc/self/maps", "r");
    if (m) {
        char line[4096];
        while (fgets(line, sizeof line, m)) {
            unsigned long s, e, off;
            char perms[8], rest[4096];
            rest[0] = 0;
            if (sscanf(line, "%lx-%lx %7s %lx %*s %*s %4095[^\n]", &s, &e, perms, &off, rest) >= 4 && perms[2] == 'x' && rest[0] == '/')
                fprintf(f, "M %lx %lx %lx %s\n", s, e, off, rest);
        }
        fclose(m);
    }
    // thread names
    size_t end = atomic_load(&pos);
    if (end > cap_words) end = cap_words;
    uint32_t seen[256]; int nseen = 0;
    for (size_t i = 0; i < end;) {
        uint64_t h = __atomic_load_n(&words[i], __ATOMIC_ACQUIRE);
        size_t cnt = h & 0xffff;
        if (h == 0) break;
        uint32_t tid = (uint32_t)(h >> 16);
        int known = 0;
        for (int k = 0; k < nseen; k++) if (seen[k] == tid) known = 1;
        if (!known && nseen < 256) {
            seen[nseen++] = tid;
            char p[64], name[64] = "";
            snprintf(p, sizeof p, "/proc/self/task/%u/comm", tid);
            FILE *c = fopen(p, "r");
            if (c) { if (fgets(name, sizeof name, c)) name[strcspn(name, "\n")] = 0; fclose(c); }
            fprintf(f, "T %u %s\n", tid, name);
        }
        i += cnt + 1;
    }
    for (size_t i = 0; i < end;) {
        uint64_t h = __atomic_load_n(&words[i], __ATOMIC_ACQUIRE);
        size_t cnt = h & 0xffff;
        if (h == 0 || i + cnt + 1 > end) break;
        fprintf(f, "S %u", (unsigned)(h >> 16));
        for (size_t k = 0; k < cnt; k++) fprintf(f, " %lx", (unsigned long)words[i + 1 + k]);
        fputc('\n', f);
        i += cnt + 1;
    }
    fclose(f);
    rename(tmp, out_path);
}

// SIGUSR1 -> snapshot (the program keeps running); handled on a dedicated thread, never in a handler
static void *flusher(void *arg) {
    (void)arg;
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    int sig;
    while (sigwait(&set, &sig) == 0) write_profile();
    return NULL;
}

// ---- every new thread gets its own timer ----
struct tramp { void *(*fn)(void *); void *arg; };
static void *thread_main(void *p) {
    struct tramp t = *(struct tramp *)p;
    free(p);
    timer_t timer = 0; int have = 0;
    if (atomic_load(&running)) { start_thread_timer(&timer); have = 1; }
    void *r = t.fn(t.arg);
    if (have) timer_delete(timer);
    return r;
}
int pthread_create(pthread_t *th, const pthread_attr_t *attr, void *(*fn)(void *), void *arg) {
    static int (*real)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
    if (!real) real = dlsym(RTLD_NEXT, "pthread_create");
    struct tramp *t = malloc(sizeof *t);
    if (!t) return real(th, attr, fn, arg);
    t->fn = fn; t->arg = arg;
    return real(th, attr, thread_main, t);
}

__attribute__((constructor)) static void prof_init(void) {
    out_path = getenv("RUSTED_PROF_OUT");
    if (!out_path) return;
    const char *hz = getenv("RUSTED_PROF_HZ");
    long h = hz ? atol(hz) : 997;
    if (h < 10) h = 10;
    if (h > 5000) h = 5000;
    interval_ns = 1000000000L / h;
    cap_words = (size_t)1 << 26;       // 512 MiB of address space, committed lazily
    words = mmap(NULL, cap_words * sizeof(uint64_t), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (words == MAP_FAILED) { words = NULL; return; }
    void *warm[8];
    backtrace(warm, 8);                 // load libgcc's unwinder now, not inside a signal handler
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_prof;
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPROF, &sa, NULL);
    // block SIGUSR1 everywhere (threads inherit it) except on the flusher thread
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &set, NULL);
    pthread_t ft;
    pthread_create(&ft, NULL, flusher, NULL);
    pthread_detach(ft);
    atomic_store(&running, 1);
    start_thread_timer(NULL);           // the main thread
}

__attribute__((destructor)) static void prof_fini(void) {
    if (!words) return;
    atomic_store(&running, 0);
    write_profile();
}

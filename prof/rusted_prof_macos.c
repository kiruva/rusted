// rusted_prof (macOS): a tiny in-process CPU sampling profiler, injected with DYLD_INSERT_LIBRARIES.
//
// macOS has no per-thread CPU timers, so a sampler thread wakes ~1000x/s, looks at every thread of the
// process and, for each one that is on a CPU right now, briefly suspends it, reads its registers and walks
// the frame-pointer chain (Apple's ABI keeps frame pointers) into a preallocated buffer. Nothing that can
// take a lock (malloc, stdio, pthread internals) runs while a thread is suspended.
//
// The output is the same text format as the Linux sampler (see rusted_prof.c), written to
// $RUSTED_PROF_OUT on exit -- or on SIGUSR1, for a snapshot of a long-running program. Images are
// reported as "M <header addr> <end of __TEXT> 0 <path>". Images that live only in the dyld shared cache
// (libsystem and friends) have no file to symbolize from, so their symbol names are resolved here with
// dladdr and reported as "Y <probe addr> <name>".
#define _DARWIN_C_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <mach/mach.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#define MAX_DEPTH 160
#define MAX_THREADS 512

static uint64_t *words;
static size_t cap_words;
static _Atomic size_t pos;
static _Atomic int running;
static long interval_ns = 1000000000L / 997;
static const char *out_path;
static pthread_t sampler_thread;
static mach_port_t flusher_port;
static _Atomic uint64_t ticks;
static uint64_t start_ns;

static struct { uint32_t tid; char name[64]; } known[MAX_THREADS];
static int nknown;

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void remember(uint32_t tid, pthread_t p) {
    for (int i = 0; i < nknown; i++) if (known[i].tid == tid) return;
    if (nknown >= MAX_THREADS) return;
    known[nknown].tid = tid;
    known[nknown].name[0] = 0;
    pthread_getname_np(p, known[nknown].name, sizeof known[nknown].name);
    nknown++;
}

// Walk the frame-pointer chain of a suspended thread. Writes up to MAX_DEPTH return addresses, innermost first.
static int walk(thread_t t, uintptr_t lo, uintptr_t hi, uint64_t *out) {
    uintptr_t pc, fp;
#if defined(__arm64__) || defined(__aarch64__)
    arm_thread_state64_t st;
    mach_msg_type_number_t cnt = ARM_THREAD_STATE64_COUNT;
    if (thread_get_state(t, ARM_THREAD_STATE64, (thread_state_t)&st, &cnt) != KERN_SUCCESS) return 0;
    pc = (uintptr_t)__darwin_arm_thread_state64_get_pc(st);
    fp = (uintptr_t)__darwin_arm_thread_state64_get_fp(st);
#elif defined(__x86_64__)
    x86_thread_state64_t st;
    mach_msg_type_number_t cnt = x86_THREAD_STATE64_COUNT;
    if (thread_get_state(t, x86_THREAD_STATE64, (thread_state_t)&st, &cnt) != KERN_SUCCESS) return 0;
    pc = (uintptr_t)st.__rip;
    fp = (uintptr_t)st.__rbp;
#else
#error unsupported architecture
#endif
    int n = 0;
    out[n++] = pc;
    while (n < MAX_DEPTH) {
        if ((fp & 7) || fp < lo || fp + 16 > hi) break;
        uintptr_t next = ((uintptr_t *)fp)[0];
        uintptr_t ret = ((uintptr_t *)fp)[1] & 0x0000ffffffffffffull; // strip pointer-authentication bits
        if (!ret) break;
        out[n++] = ret;
        if (next <= fp) break;
        fp = next;
    }
    return n;
}

static void record(thread_t t, const uint64_t *stk, int n) {
    size_t at = atomic_fetch_add_explicit(&pos, (size_t)n + 1, memory_order_relaxed);
    if (at + (size_t)n + 1 > cap_words) return;
    for (int i = 0; i < n; i++) words[at + 1 + i] = stk[i];
    // header last: thread id and frame count; a zero header marks an unfinished record
    __atomic_store_n(&words[at], ((uint64_t)(uint32_t)t << 16) | (uint64_t)n, __ATOMIC_RELEASE);
}

static void tick(mach_port_t self) {
    thread_act_array_t list;
    mach_msg_type_number_t count;
    if (task_threads(mach_task_self(), &list, &count) != KERN_SUCCESS) return;
    for (mach_msg_type_number_t i = 0; i < count; i++) {
        thread_t t = list[i];
        if (t != self && t != flusher_port) {
            thread_basic_info_data_t bi;
            mach_msg_type_number_t ic = THREAD_BASIC_INFO_COUNT;
            if (thread_info(t, THREAD_BASIC_INFO, (thread_info_t)&bi, &ic) == KERN_SUCCESS && bi.run_state == TH_STATE_RUNNING && !(bi.flags & TH_FLAGS_IDLE)) {
                pthread_t p = pthread_from_mach_thread_np(t);   // takes pthread's lock: only while nothing is suspended
                if (p) {
                    uintptr_t hi = (uintptr_t)pthread_get_stackaddr_np(p);
                    uintptr_t lo = hi - pthread_get_stacksize_np(p);
                    remember((uint32_t)t, p);
                    uint64_t stk[MAX_DEPTH];
                    int n = 0;
                    if (thread_suspend(t) == KERN_SUCCESS) {
                        n = walk(t, lo, hi, stk);
                        thread_resume(t);
                    }
                    if (n > 0) record(t, stk, n);
                }
            }
        }
        mach_port_deallocate(mach_task_self(), t);
    }
    vm_deallocate(mach_task_self(), (vm_address_t)list, count * sizeof(thread_t));
}

static void *sampler(void *arg) {
    (void)arg;
    mach_port_t self = mach_thread_self();
    struct timespec ts = {0, interval_ns};
    while (atomic_load_explicit(&running, memory_order_relaxed)) {
        tick(self);
        atomic_fetch_add_explicit(&ticks, 1, memory_order_relaxed);
        nanosleep(&ts, NULL);
    }
    return NULL;
}

// ---- output ----

struct image { uint64_t start, end; const char *path; int on_disk; };

static uint64_t text_size(const struct mach_header_64 *h) {
    const struct load_command *lc = (const struct load_command *)(h + 1);
    for (uint32_t i = 0; i < h->ncmds; i++) {
        if (lc->cmd == LC_SEGMENT_64) {
            const struct segment_command_64 *sc = (const struct segment_command_64 *)lc;
            if (strcmp(sc->segname, "__TEXT") == 0) return sc->vmsize;
        }
        lc = (const struct load_command *)((const char *)lc + lc->cmdsize);
    }
    return 0;
}

// open-addressing set of probe addresses
struct aset { uint64_t *keys; size_t cap, len; };
static void aset_add(struct aset *s, uint64_t k) {
    if (!k) return;
    if (s->len * 2 >= s->cap) {
        size_t ncap = s->cap ? s->cap * 2 : 4096;
        uint64_t *nk = calloc(ncap, sizeof *nk);
        if (!nk) return;
        for (size_t i = 0; i < s->cap; i++)
            if (s->keys[i]) { size_t h = (s->keys[i] * 0x9E3779B97F4A7C15ull) % ncap; while (nk[h]) h = (h + 1) % ncap; nk[h] = s->keys[i]; }
        free(s->keys);
        s->keys = nk; s->cap = ncap;
    }
    size_t h = (k * 0x9E3779B97F4A7C15ull) % s->cap;
    while (s->keys[h]) { if (s->keys[h] == k) return; h = (h + 1) % s->cap; }
    s->keys[h] = k; s->len++;
}

static void write_profile(void) {
    if (!out_path || !words) return;
    char tmp[4096];
    snprintf(tmp, sizeof tmp, "%s.tmp", out_path);
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    uint64_t t = ticks, el = now_ns() - start_ns;
    long hz = (el && t) ? (long)((t * 1000000000ull + el / 2) / el) : 1000000000L / interval_ns;
    fprintf(f, "HZ %ld\n", hz < 1 ? 1 : hz);

    uint32_t nimg = _dyld_image_count();
    struct image *imgs = calloc(nimg ? nimg : 1, sizeof *imgs);
    uint32_t ni = 0;
    for (uint32_t i = 0; imgs && i < nimg; i++) {
        const struct mach_header *mh = _dyld_get_image_header(i);
        const char *path = _dyld_get_image_name(i);
        if (!mh || !path || mh->magic != MH_MAGIC_64) continue;
        uint64_t sz = text_size((const struct mach_header_64 *)mh);
        if (!sz) continue;
        int on_disk = access(path, R_OK) == 0;
        imgs[ni++] = (struct image){(uint64_t)(uintptr_t)mh, (uint64_t)(uintptr_t)mh + sz, path, on_disk};
        if (strchr(path, '\n') == NULL) fprintf(f, "M %llx %llx 0 %s\n", (unsigned long long)(uintptr_t)mh, (unsigned long long)((uintptr_t)mh + sz), path);
    }

    size_t end = atomic_load(&pos);
    if (end > cap_words) end = cap_words;
    // threads seen, and the set of addresses that need dladdr
    struct aset set = {0};
    for (size_t i = 0; i < end;) {
        uint64_t h = __atomic_load_n(&words[i], __ATOMIC_ACQUIRE);
        size_t cnt = h & 0xffff;
        if (h == 0 || i + cnt + 1 > end) break;
        for (size_t k = 0; k < cnt; k++) {
            uint64_t ip = words[i + 1 + k];
            aset_add(&set, k == 0 ? ip : ip - 1);   // a return address points past the call
        }
        i += cnt + 1;
    }
    for (int i = 0; i < nknown; i++) fprintf(f, "T %u %s\n", known[i].tid, known[i].name);
    for (size_t i = 0; i < set.cap; i++) {
        uint64_t a = set.keys ? set.keys[i] : 0;
        if (!a) continue;
        for (uint32_t m = 0; m < ni; m++) {
            if (a >= imgs[m].start && a < imgs[m].end) {
                if (!imgs[m].on_disk) {
                    Dl_info di;
                    if (dladdr((void *)(uintptr_t)a, &di) && di.dli_sname && !strchr(di.dli_sname, '\n'))
                        fprintf(f, "Y %llx %s\n", (unsigned long long)a, di.dli_sname);
                }
                break;
            }
        }
    }
    free(set.keys);
    free(imgs);
    for (size_t i = 0; i < end;) {
        uint64_t h = __atomic_load_n(&words[i], __ATOMIC_ACQUIRE);
        size_t cnt = h & 0xffff;
        if (h == 0 || i + cnt + 1 > end) break;
        fprintf(f, "S %u", (unsigned)(h >> 16));
        for (size_t k = 0; k < cnt; k++) fprintf(f, " %llx", (unsigned long long)words[i + 1 + k]);
        fputc('\n', f);
        i += cnt + 1;
    }
    fclose(f);
    rename(tmp, out_path);
}

// SIGUSR1 -> snapshot (the program keeps running); handled on a dedicated thread, never in a handler
static void *flusher(void *arg) {
    (void)arg;
    flusher_port = mach_thread_self();
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    int sig;
    while (sigwait(&set, &sig) == 0) write_profile();
    return NULL;
}

__attribute__((constructor)) static void prof_init(void) {
    out_path = getenv("RUSTED_PROF_OUT");
    if (!out_path) return;
    out_path = strdup(out_path);
    // do not profile (and overwrite our output from) programs the program starts
    unsetenv("DYLD_INSERT_LIBRARIES");
    unsetenv("RUSTED_PROF_OUT");
    const char *hz = getenv("RUSTED_PROF_HZ");
    long h = hz ? atol(hz) : 997;
    if (h < 10) h = 10;
    if (h > 5000) h = 5000;
    interval_ns = 1000000000L / h;
    cap_words = (size_t)1 << 26;       // 512 MiB of address space, committed lazily
    words = mmap(NULL, cap_words * sizeof(uint64_t), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
    if (words == MAP_FAILED) { words = NULL; return; }
    // block SIGUSR1 everywhere (threads inherit it) except on the flusher thread
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &set, NULL);
    pthread_t ft;
    pthread_create(&ft, NULL, flusher, NULL);
    pthread_detach(ft);
    while (!flusher_port) usleep(100);  // the sampler must never suspend it
    start_ns = now_ns();
    atomic_store(&running, 1);
    if (pthread_create(&sampler_thread, NULL, sampler, NULL) != 0) atomic_store(&running, 0);
}

__attribute__((destructor)) static void prof_fini(void) {
    if (!words) return;
    if (atomic_exchange(&running, 0)) pthread_join(sampler_thread, NULL);
    write_profile();
}

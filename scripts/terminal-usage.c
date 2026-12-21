// Sample one macOS terminal process. Child processes have separate counters.
#include <inttypes.h>
#include <libproc.h>
#include <limits.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>

int main(int argc, char **argv) {
    if (argc != 2) return 1;
    char *end;
    long pid = strtol(argv[1], &end, 10);
    if (*end || pid <= 0 || pid > INT_MAX) return 1;

    mach_timebase_info_data_t tb;
    if (mach_timebase_info(&tb) != KERN_SUCCESS) return 1;
    struct rusage_info_v0 info = {0};
    if (proc_pid_rusage((int)pid, RUSAGE_INFO_V0, (rusage_info_t *)&info) != 0) {
        perror("proc_pid_rusage");
        return 1;
    }
    double ns = (double)tb.numer / tb.denom;
    printf("{\"wall_ns\":%.0f,\"cpu_ns\":%.0f,\"wakeups\":%" PRIu64
           ",\"footprint_bytes\":%" PRIu64 "}\n",
           mach_absolute_time() * ns, (info.ri_user_time + info.ri_system_time) * ns,
           info.ri_interrupt_wkups, info.ri_phys_footprint);
    return 0;
}

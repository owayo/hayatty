#include <CoreServices/CoreServices.h>
#include <dispatch/dispatch.h>
#include <stdbool.h>

extern void hayatty_git_changed(void *context, bool invalid);

static void changed(ConstFSEventStreamRef stream, void *context, size_t count,
                    void *paths, const FSEventStreamEventFlags flags[],
                    const FSEventStreamEventId ids[]) {
    // Directory-level events suffice. No path or file content reaches the UI.
    (void)stream;
    (void)paths;
    (void)ids;
    bool invalid = false;
    for (size_t i = 0; i < count; i++) {
        if (flags[i] & (kFSEventStreamEventFlagRootChanged | kFSEventStreamEventFlagUnmount)) {
            invalid = true;
            break;
        }
    }
    hayatty_git_changed(context, invalid);
}

FSEventStreamRef hayatty_watch_git(const char *path, const void *info,
                                  const void *(*retain)(const void *),
                                  void (*release)(const void *)) {
    CFStringRef dir = CFStringCreateWithFileSystemRepresentation(NULL, path);
    if (!dir) return NULL;
    const void *paths[] = {dir};
    CFArrayRef array = CFArrayCreate(NULL, paths, 1, &kCFTypeArrayCallBacks);
    CFRelease(dir);
    if (!array) return NULL;
    FSEventStreamContext context = {0, (void *)info, retain, release, NULL};
    FSEventStreamRef stream = FSEventStreamCreate(NULL, changed, &context, array,
        kFSEventStreamEventIdSinceNow, 0.2, kFSEventStreamCreateFlagWatchRoot);
    CFRelease(array);
    if (!stream) return NULL;
    FSEventStreamSetDispatchQueue(stream, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0));
    if (!FSEventStreamStart(stream)) {
        FSEventStreamInvalidate(stream);
        FSEventStreamRelease(stream);
        return NULL;
    }
    return stream;
}

void hayatty_stop_git_watch(FSEventStreamRef stream) {
    FSEventStreamStop(stream);
    FSEventStreamInvalidate(stream);
    FSEventStreamRelease(stream);
}

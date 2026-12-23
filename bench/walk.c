// Same job in every language: walk one tree, lstat every entry, sum allocated bytes.
#define _GNU_SOURCE
#include <dirent.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
static unsigned long long bytes, count;
static void walk(int fd) {
    DIR *d = fdopendir(fd);
    if (!d) { close(fd); return; }
    struct dirent *e;
    while ((e = readdir(d))) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        struct stat s;
        if (fstatat(fd, e->d_name, &s, AT_SYMLINK_NOFOLLOW)) continue;
        bytes += s.st_blocks * 512ULL;
        count++;
        if (S_ISDIR(s.st_mode)) {
            int c = openat(fd, e->d_name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
            if (c >= 0) walk(c);
        }
    }
    closedir(d);
}
int main(int argc, char **argv) {
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY);
    if (fd < 0) return 1;
    walk(fd);
    printf("%llu %llu\n", count, bytes);
}

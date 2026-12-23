#include <cstdio>
#include <filesystem>
#include <sys/stat.h>
namespace fs = std::filesystem;
static unsigned long long bytes, count;
static void walk(const fs::path &dir) {
    std::error_code ec;
    for (fs::directory_iterator it(dir, ec), end; !ec && it != end; it.increment(ec)) {
        struct stat s;
        if (lstat(it->path().c_str(), &s)) continue;
        bytes += s.st_blocks * 512ULL;
        count++;
        if (S_ISDIR(s.st_mode)) walk(it->path());
    }
}
int main(int, char **argv) {
    walk(argv[1]);
    std::printf("%llu %llu\n", count, bytes);
}

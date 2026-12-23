#include <locale.h>
#include <ncurses.h>
#include <stdio.h>
int main(void) {
    setlocale(LC_ALL, "C.UTF-8");
    initscr(); start_color(); use_default_colors(); curs_set(0);
    for (int i = 0; i < 6; i++) init_pair(i + 1, 33 + i, -1), init_pair(i + 11, 33 + i, 236);
    init_pair(7, 36, -1); init_pair(17, 36, 236); init_pair(18, -1, 236); init_pair(8, -1, -1);
    for (int frame = 0; frame < 3000; frame++) {
        int cur = frame % 200, top = cur > 27 ? cur - 27 : 0;
        erase();
        attron(A_BOLD); mvaddstr(0, 0, "diskbroom bench"); attroff(A_BOLD);
        for (int y = 0; y < 28; y++) {
            int i = top + y, on = i == cur ? 10 : 0, w = 40 * (200 - i) / 200;
            char name[80];
            snprintf(name, sizeof name, "/home/user/project-%d/node_modules", i);
            attrset(COLOR_PAIR(i % 6 + 1 + on)); mvaddstr(2 + y, 0, "■ ");
            attrset(COLOR_PAIR(8 + on) | (on ? A_BOLD : 0)); printw("%-60s", name);
            attrset(COLOR_PAIR(7 + on)); for (int k = 0; k < 40; k++) addstr(k < w ? "█" : " ");
            attrset(COLOR_PAIR(8 + on) | (on ? A_BOLD : 0)); printw("%8d MB", (200 - i) * 7);
        }
        attrset(0); refresh();
    }
    endwin();
}

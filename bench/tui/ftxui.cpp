#include <ftxui/dom/elements.hpp>
#include <ftxui/screen/screen.hpp>
#include <iostream>
#include <string>
using namespace ftxui;
int main() {
  auto screen = Screen::Create(Dimension::Fixed(128), Dimension::Fixed(34));
  std::string reset;
  for (int frame = 0; frame < 3000; frame++) {
    int cur = frame % 200, top = cur > 27 ? cur - 27 : 0;
    Elements rows{text("diskbroom bench") | bold, text("")};
    for (int y = 0; y < 28; y++) {
      int i = top + y;
      std::string bar, mb = std::to_string((200 - i) * 7);
      for (int k = 0; k < 40 * (200 - i) / 200; k++) bar += "█";
      auto row = hbox({text("■ ") | color(Color::Palette256(33 + i % 6)),
                       text("/home/user/project-" + std::to_string(i) + "/node_modules") | size(WIDTH, EQUAL, 60),
                       text(bar) | color(Color::Palette256(36)) | size(WIDTH, EQUAL, 40),
                       text(std::string(8 - mb.size(), ' ') + mb + " MB")});
      rows.push_back(i == cur ? row | bold | bgcolor(Color::Palette256(236)) : row);
    }
    screen.Clear();
    Render(screen, vbox(rows));
    std::cout << reset << screen.ToString() << std::flush;
    reset = screen.ResetPosition();
  }
}

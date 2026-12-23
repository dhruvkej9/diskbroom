package main

import (
	"fmt"
	"os"
	"strings"

	tea "github.com/charmbracelet/bubbletea"
	"github.com/charmbracelet/lipgloss"
)

type model int
type tick struct{}

func next() tea.Msg { return tick{} }

func (m model) Init() tea.Cmd { return next }
func (m model) Update(msg tea.Msg) (tea.Model, tea.Cmd) {
	if _, ok := msg.(tick); ok {
		if m == 2999 {
			return m, tea.Quit
		}
		return m + 1, next
	}
	return m, nil
}

var bar = lipgloss.NewStyle().Foreground(lipgloss.Color("36"))
var on = lipgloss.NewStyle().Background(lipgloss.Color("236")).Bold(true)

func (m model) View() string {
	cur := int(m) % 200
	top := max(cur-27, 0)
	var b strings.Builder
	b.WriteString("diskbroom bench\n\n")
	for y := 0; y < 28; y++ {
		i := top + y
		name := fmt.Sprintf("%-60s", fmt.Sprintf("/home/user/project-%d/node_modules", i))
		if i == cur {
			name = on.Render(name)
		}
		box := lipgloss.NewStyle().Foreground(lipgloss.Color(fmt.Sprint(33 + i%6))).Render("■ ")
		fmt.Fprintf(&b, "%s%s%s%8d MB\n", box, name, bar.Render(fmt.Sprintf("%-40s", strings.Repeat("█", 40*(200-i)/200))), (200-i)*7)
	}
	return b.String()
}

func main() {
	if _, err := tea.NewProgram(model(0)).Run(); err != nil {
		os.Exit(1)
	}
}

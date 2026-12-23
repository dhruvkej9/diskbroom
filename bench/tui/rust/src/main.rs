use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect, style::{Color, Style, Stylize}, text::{Line, Span}};
fn main() {
    let area = Rect::new(0, 0, 128, 34);
    let mut t = Terminal::with_options(CrosstermBackend::new(std::io::stdout()), TerminalOptions { viewport: Viewport::Fixed(area) }).unwrap();
    print!("\x1b[2J");
    for frame in 0..3000usize {
        let cur = frame % 200;
        let top = cur.saturating_sub(27);
        t.draw(|f| {
            f.render_widget(Line::from("diskbroom bench".bold()), Rect::new(0, 0, 128, 1));
            for y in 0..28 {
                let i = top + y;
                let w = 40 * (200 - i) / 200;
                let l = Line::from(vec![
                    Span::styled("■ ", Color::Indexed(33 + (i % 6) as u8)),
                    Span::raw(format!("{:<60}", format!("/home/user/project-{i}/node_modules"))),
                    Span::styled(format!("{:<40}", "█".repeat(w)), Color::Indexed(36)),
                    Span::raw(format!("{:>8} MB", (200 - i) * 7)),
                ]);
                let l = if i == cur { l.style(Style::new().bg(Color::Indexed(236)).bold()) } else { l };
                f.render_widget(l, Rect::new(0, 2 + y as u16, 128, 1));
            }
        }).unwrap();
    }
}

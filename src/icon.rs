//! プロセスの種類を表すアイコン。Nerd Fontsの文字を使う。

use ratatui::style::Color;

const SHELL: (char, Color) = ('\u{e795}', Color::Indexed(250));
const OTHER: (char, Color) = ('\u{f013}', Color::Indexed(245));

/// `summary`は一覧に出す短い表記。
pub fn of(summary: &str) -> (char, Color) {
    let mut words = summary.split_whitespace();
    let program = words.next().unwrap_or_default();
    // ログインシェルの「-zsh」と、表題を付けたプロセスの「nginx:」
    let program = program.trim_start_matches('-').trim_end_matches(':');
    let is_claude = program == "claude"
        || words
            .next()
            .is_some_and(|script| script.contains("claude-code"));
    if is_claude {
        return ('\u{ec82}', Color::Indexed(173));
    }
    match program {
        "zsh" => ('\u{e957}', Color::Indexed(179)),
        "sh" | "bash" | "dash" | "ash" | "fish" => SHELL,
        "herdr" => ('\u{f0cc6}', Color::Indexed(255)),
        "tmux" => ('\u{e94c}', Color::Indexed(71)),
        "node" | "tsx" | "npm" | "pnpm" | "yarn" => ('\u{e718}', Color::Indexed(113)),
        "deno" => ('\u{e7c0}', Color::Indexed(255)),
        "bun" => ('\u{e76f}', Color::Indexed(223)),
        "python" | "uv" | "gunicorn" | "uvicorn" => ('\u{e73c}', Color::Indexed(221)),
        "ruby" => ('\u{e739}', Color::Indexed(167)),
        "perl" => ('\u{e769}', Color::Indexed(67)),
        "php" | "php-fpm" => ('\u{e73d}', Color::Indexed(104)),
        "java" => ('\u{e738}', Color::Indexed(173)),
        "go" | "gopls" => ('\u{e724}', Color::Indexed(80)),
        "cargo" | "rustc" | "rust-analyzer" => ('\u{e7a8}', Color::Indexed(173)),
        "nvim" => ('\u{e83a}', Color::Indexed(113)),
        "vim" | "vi" => ('\u{e7c5}', Color::Indexed(71)),
        "git" | "lazygit" => ('\u{e702}', Color::Indexed(202)),
        "gh" => ('\u{e709}', Color::Indexed(255)),
        "ssh" | "sshd" | "ssh-agent" => ('\u{e8b1}', Color::Indexed(250)),
        "docker"
        | "dockerd"
        | "docker-proxy"
        | "docker-init"
        | "containerd"
        | "containerd-shim"
        | "containerd-shim-runc-v2" => ('\u{e7b0}', Color::Indexed(39)),
        "postgres" | "psql" => ('\u{e76e}', Color::Indexed(74)),
        "mysqld" | "mysql" | "mariadbd" => ('\u{e704}', Color::Indexed(74)),
        "mongod" => ('\u{e7a4}', Color::Indexed(71)),
        "redis-server" | "redis-cli" | "valkey-server" => ('\u{e76d}', Color::Indexed(203)),
        "nginx" => ('\u{e776}', Color::Indexed(35)),
        _ => OTHER,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_chosen_from_the_program_or_its_script() {
        let icon = |summary| of(summary).0;
        assert_eq!(icon("claude --resume"), '\u{ec82}');
        assert_eq!(icon("node @anthropic-ai/claude-code"), '\u{ec82}');
        assert_eq!(icon("node mail-worker.js"), '\u{e718}');
        assert_eq!(icon("-zsh"), '\u{e957}');
        assert_eq!(icon("nginx: worker process"), '\u{e776}');
        assert_eq!(icon("sh: gunicorn web"), SHELL.0);
        assert_eq!(icon("herdr"), '\u{f0cc6}');
        assert_eq!(icon("my-daemon"), OTHER.0);
        assert_eq!(icon(""), OTHER.0);
    }
}

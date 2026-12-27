//! 長いコマンドラインから、何が動いているかを表す短い表記を作る。

const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ash", "fish"];
const INTERPRETERS: [&str; 9] = [
    "node", "python", "ruby", "perl", "php", "deno", "bun", "java", "tsx",
];
/// 次の引数を値として取る、スクリプト名より前に現れうるオプション。
const OPTIONS_WITH_VALUE: [&str; 11] = [
    "-r",
    "--require",
    "--import",
    "--loader",
    "-cp",
    "-classpath",
    "--class-path",
    "-W",
    "-X",
    "-I",
    "-C",
];
/// これだけでは何のプログラムか分からないファイル名。
const GENERIC_STEMS: [&str; 8] = [
    "index", "main", "cli", "server", "app", "start", "run", "__main__",
];

pub fn summarize(args: &[String]) -> String {
    let split: Vec<String>;
    // Chromeなどは、コマンドライン全体を1つの引数に書き換える
    let args = match args {
        [only] if only.contains(" -") && !only.contains(": ") => {
            split = only.split_whitespace().map(str::to_string).collect();
            &split
        }
        _ => args,
    };
    let Some((program, rest)) = args.split_first() else {
        return String::new();
    };
    // 「nginx: worker process」のように、プロセス自身が付けた表題と、「[kworker/0:1]」のようなカーネルスレッド
    if program.contains(": ") || program.ends_with(':') || program.starts_with('[') {
        return shorten_all(args);
    }
    let program = basename(program);
    let family = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if SHELLS.contains(&program) {
        return summarize_shell(program, rest);
    }
    if INTERPRETERS.contains(&family) {
        return summarize_script(family, rest);
    }
    join(program, &shorten_all(rest))
}

pub fn summarize_line(line: &str) -> String {
    // BusyBoxのpsは、プロセス名がコマンドと違うと「{node-MainThread} node …」のように前置きする
    let line = line
        .strip_prefix('{')
        .and_then(|rest| rest.split_once("} "))
        .map_or(line, |(_, command)| command);
    let args: Vec<_> = line.split_whitespace().map(str::to_string).collect();
    summarize(&args)
}

fn summarize_shell(shell: &str, args: &[String]) -> String {
    let command_flag = args
        .iter()
        .take_while(|arg| arg.starts_with('-'))
        .position(|arg| !arg.starts_with("--") && arg.ends_with('c'));
    let Some(flag) = command_flag else {
        return join(shell, &shorten_all(args));
    };
    let mut script = args[flag + 1..].join(" ");
    while script.starts_with("cd ") {
        match script.split_once("&&") {
            Some((_, rest)) => script = rest.trim_start().to_string(),
            None => break,
        }
    }
    let words: Vec<_> = script
        .split_whitespace()
        .map(|word| word.trim_matches(['\'', '"']).to_string())
        .collect();
    let words = words.strip_prefix(&["exec".to_string()]).unwrap_or(&words);
    format!("{shell}: {}", shorten_all(words))
}

fn summarize_script(interpreter: &str, args: &[String]) -> String {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "-jar" | "-m" => break,
            "-e" | "-c" | "--eval" | "-p" | "--print" => {
                return join(interpreter, &args[index..].join(" "));
            }
            option if OPTIONS_WITH_VALUE.contains(&option) => index += 2,
            option if option.starts_with('-') => index += 1,
            _ => break,
        }
    }
    let Some(target) = args.get(index) else {
        return join(interpreter, &shorten_all(args));
    };
    let (target, rest) = match (target.as_str(), args.get(index + 1)) {
        ("-jar", Some(jar)) => (script_name(jar), &args[index + 2..]),
        ("-m", Some(module)) => (format!("-m {module}"), &args[index + 2..]),
        (class, _) if interpreter == "java" && !class.contains('/') => {
            let class = class.rsplit('.').next().unwrap_or(class);
            (class.to_string(), &args[index + 1..])
        }
        (script, _) => (script_name(script), &args[index + 1..]),
    };
    join(&join(interpreter, &target), &shorten_all(rest))
}

fn script_name(path: &str) -> String {
    let parts: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    let Some((file, parents)) = parts.split_last() else {
        return path.to_string();
    };
    let stem = file.split('.').next().unwrap_or(file);
    if !GENERIC_STEMS.contains(&stem) {
        return file.to_string();
    }
    if let Some(modules) = parents.iter().rposition(|part| *part == "node_modules") {
        return match &parents[modules + 1..] {
            [scope, package, ..] if scope.starts_with('@') => format!("{scope}/{package}"),
            [package, ..] => package.to_string(),
            [] => file.to_string(),
        };
    }
    match parents.last() {
        Some(parent) if *parent != "." => format!("{parent}/{file}"),
        _ => file.to_string(),
    }
}

fn shorten_all(args: &[String]) -> String {
    let short: Vec<_> = args
        .iter()
        .flat_map(|arg| arg.split(' '))
        .map(shorten_path)
        .collect();
    short.join(" ")
}

fn shorten_path(arg: &str) -> String {
    if arg.contains("://") {
        return arg.to_string();
    }
    if let Some((key, value)) = arg.split_once('=') {
        return format!("{key}={}", shorten_path(value));
    }
    let is_path = ["/", "./", "../", "~/"]
        .iter()
        .any(|prefix| arg.starts_with(prefix));
    if is_path {
        basename(arg).to_string()
    } else {
        arg.to_string()
    }
}

fn basename(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit('/').next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

fn join(head: &str, tail: &str) -> String {
    if tail.is_empty() {
        head.to_string()
    } else {
        format!("{head} {tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_command_lines_start_with_what_is_running() {
        for (line, expected) in [
            (
                "/usr/lib/postgresql/16/bin/postgres -D /var/lib/postgresql/data",
                "postgres -D data",
            ),
            (
                "/usr/bin/node --max-old-space-size=4096 -r ./trace.js /srv/app/dist/worker.js --port 80",
                "node worker.js --port 80",
            ),
            ("node /srv/app/dist/index.js", "node dist/index.js"),
            (
                "node /srv/node_modules/.bin/vite --host",
                "node vite --host",
            ),
            (
                "node /srv/node_modules/@biomejs/biome/bin/index.js lint",
                "node @biomejs/biome lint",
            ),
            (
                "/opt/venv/bin/python3.12 -m uvicorn app.main:app",
                "python -m uvicorn app.main:app",
            ),
            (
                "/usr/bin/python3 -u /opt/tools/report.py",
                "python report.py",
            ),
            (
                "/opt/jdk/bin/java -Xmx2g -cp /a.jar:/b.jar com.example.batch.Importer",
                "java Importer",
            ),
            (
                "java -Xmx2g -jar /app/build/libs/api-1.0.jar --spring.profiles.active=dev",
                "java api-1.0.jar --spring.profiles.active=dev",
            ),
            (
                "/bin/sh -c cd /app && exec /usr/local/bin/gunicorn web",
                "sh: gunicorn web",
            ),
            (
                "/bin/bash /docker-entrypoint.sh redis",
                "bash docker-entrypoint.sh redis",
            ),
            (
                "nginx: master process /usr/sbin/nginx -g daemon off;",
                "nginx: master process nginx -g daemon off;",
            ),
            (
                "curl https://example.com/a/b",
                "curl https://example.com/a/b",
            ),
            (
                "tool --config=/etc/tool/prod.yaml",
                "tool --config=prod.yaml",
            ),
            ("[kworker/0:1-events]", "[kworker/0:1-events]"),
            ("-zsh", "-zsh"),
            (
                "{node-MainThread} node /app/node_modules/.bin/playwright-mcp",
                "node playwright-mcp",
            ),
            ("sh -c 'playwright-mcp'", "sh: playwright-mcp"),
            ("node", "node"),
            ("", ""),
        ] {
            assert_eq!(summarize_line(line), expected, "{line}");
        }
    }

    #[test]
    fn program_path_with_spaces_is_kept_whole() {
        let args = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string(),
            "--type=renderer".to_string(),
        ];
        assert_eq!(summarize(&args), "Google Chrome --type=renderer");
    }

    #[test]
    fn command_line_rewritten_into_one_argument_is_split() {
        let args = ["/opt/google/chrome/chrome --type=gpu-process".to_string()];
        assert_eq!(summarize(&args), "chrome --type=gpu-process");
    }
}

# mktop

ホストとDockerコンテナを1画面で監視するTUIシステムモニター。
[bottom (btm)](https://github.com/ClementTsang/bottom)のシステム監視と、[dtop](https://github.com/amir20/dtop)のコンテナ監視を統合する。

![mktopの画面](docs/screenshot.png)

## 特徴

- **ホスト**: CPU（コア別）・メモリ・ネットワーク・ディスクI/Oのグラフ、ディスク使用量、温度、プロセス一覧
- **コンテナ**: CPU・メモリ・ネットワーク・ディスクI/O、ログの追従、起動・停止・再起動・削除
- **両者の連動**: コンテナ一覧でカーソルを動かすと、プロセス一覧がそのコンテナに切り替わり、CPU・メモリ・ネットワーク・ディスクのグラフに使用量が重なる。`Esc`でホスト全体の表示に戻る。プロセス一覧には所属コンテナ名を表示する
- **複数のDockerホスト**: `unix://`・`tcp://`・`ssh://`

## インストール

Rust 1.98以降が必要。

```sh
cargo install --locked --git https://github.com/miya10kei/mktop
```

## 使い方

```sh
mktop                                     # ローカル（DOCKER_HOSTとdocker contextに従う）
mktop -H local -H ssh://user@server       # 複数のDockerホスト
mktop --no-docker                         # ホストだけを監視
```

| オプション | 内容 |
| --- | --- |
| `-H, --host <HOST>` | 接続するDockerホスト（複数指定可、既定は`local`） |
| `-a, --all` | 停止中のコンテナも表示する |
| `--no-docker` | Dockerに接続しない |
| `-i, --interval <ミリ秒>` | ホストの更新間隔（既定は1000） |

## キー操作

| 対象 | キー | 動作 |
| --- | --- | --- |
| 全体 | `Tab` / `Shift+Tab` | パネルの移動 |
| 全体 | `e` | パネルの拡大 |
| 全体 | `+` / `-` | グラフの時間幅 |
| 全体 | `f` | 表示の一時停止 |
| 全体 | `Esc` | 絞り込み・拡大・連動の解除 |
| 全体 | `?` / `q` | ヘルプ / 終了 |
| 一覧 | `/` | 絞り込み |
| 一覧 | `c` `m` `n` | CPU・メモリ・名前で並び替え（再度押すと逆順） |
| コンテナ | `↑` `↓` | コンテナの移動（プロセスとグラフも切り替わる） |
| コンテナ | `Enter` | 連動の切り替え |
| コンテナ | `l` | ログ |
| コンテナ | `s` `r` `D` | 起動/停止・再起動・削除 |
| コンテナ | `a` `u` | 停止中も表示・作成日時で並び替え |
| プロセス | `x` / `X` | SIGTERM / SIGKILL |
| プロセス | `p` | PIDで並び替え |

停止・再起動・削除とシグナル送信は、確認してから実行する。

## 制約

- プロセスとコンテナの対応はcgroupから判定するため、mktopとDockerデーモンが同じLinux上にあるときだけ分かる。macOS、開発コンテナの中、リモートホストなどでは、連動時のプロセス一覧を`docker top`の結果で代用する（シグナルは送れない）
- コンテナのCPU%は`docker stats`と同じく1コアで100%。グラフに重ねるときは、そのDockerホスト全体を100%として換算する

## 開発

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

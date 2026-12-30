# mktop

ホストとDockerコンテナを1画面で監視するTUIシステムモニター。
[bottom (btm)](https://github.com/ClementTsang/bottom)のシステム監視と、[dtop](https://github.com/amir20/dtop)のコンテナ監視を統合する。

![mktopの画面](docs/screenshot.png)

## 特徴

- **ホスト**: CPU（コア別）・メモリ・ネットワーク・ディスクI/Oのグラフ、ディスク別の使用量・空き容量・読み書き速度、温度、プロセス一覧（CPU・メモリ・状態・稼働時間など。広いほど多くの列を表示し、`e`で拡大できる）
- **コンテナ**: CPU・メモリ・ネットワーク・ディスクI/O、ログの追従、起動・停止・再起動・削除
- **両者の連動**: 起動時はCPU使用率が最も高いコンテナを選ぶ。コンテナ一覧でカーソルを動かすと、プロセス一覧がそのコンテナに切り替わり、CPU・メモリ・ネットワーク・ディスクのグラフに使用量が重なる。`Esc`でホスト全体の表示に戻る。プロセス一覧には所属コンテナ名を表示する
- **短いコマンド表示**: パスや起動オプションを省き、`node worker.js`のように何が動いているかを先に示す
- **アイコン**: `node`・`python`・`claude`など、プロセスの種類をアイコンで示す。端末に[Nerd Fonts](https://www.nerdfonts.com/)（3.0.0以降）が必要。ない場合は`--no-icons`で消す
- **ツリー表示**: `t`で、プロセスを親子関係のツリーに切り替える。並び替えには子孫を含めた合計を使い、絞り込み中は一致した行の祖先も残す
- **複数のDockerホスト**: `unix://`・`tcp://`・`ssh://`

## インストール

[mise](https://mise.jdx.dev/)で入れる。ビルド済みのバイナリを使うため、RustやCコンパイラは要らない。

```sh
mise use -g github:miya10kei/mktop
```

対応環境はLinux（x86_64・arm64）とmacOS（arm64）。同じバイナリを[Releases](https://github.com/miya10kei/mktop/releases)からも取得できる。

miseは、公開から一定時間（既定は24時間、`minimum_release_age`で変更可）が過ぎるまで新しい版を選ばない。公開直後に使う場合は、mktopだけ対象から外す。

```sh
mise use -g 'github:miya10kei/mktop[minimum_release_age=0s]'
```

ソースからビルドするには、Rust 1.98以降とCコンパイラ（リンクに使う）が必要。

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
| `-t, --tree` | プロセスをツリーで表示する |
| `--no-icons` | プロセスのアイコンを表示しない |
| `--no-docker` | Dockerに接続しない |
| `-i, --interval <ミリ秒>` | ホストの更新間隔（既定は1000） |

## シェルの補完

`mktop completion <シェル>`が補完スクリプトを出力する。`bash`・`zsh`・`fish`・`elvish`・`powershell`に対応する。

```sh
source <(mktop completion zsh)            # ~/.zshrc（compinitより後に書く）
source <(mktop completion bash)           # ~/.bashrc
mktop completion fish | source            # ~/.config/fish/config.fish
```

## ターミナル下部での常時表示

高さが19行以下（幅50以上）のペインでは、常時表示用の画面に自動で切り替わる。ペインを広げると全画面表示に戻る。

![常時表示の画面](docs/dock.png)

| ペインの高さ | 表示 |
| --- | --- |
| 1〜2行 | ホストの使用量とコンテナの一覧を1〜2行に要約 |
| 3〜19行 | 同じ幅の3列（コンテナ、プロセス、ホスト）。幅110未満では2列になり、プロセスは`Tab`で切り替える |
| 20行以上 | 全画面表示 |

- ホストのCPUとメモリは、使用率に「使用中のコア数/全コア数」「使用量/総容量」を添える（幅110以上、または高さ2行のとき。2列の表示では幅72以上）
- コンテナには、使えるコア数（`CORES`）とメモリの上限も表示する。割り当てがなければDockerホスト全体の量になる
- `NAME`の幅はコンテナ名の長さに合わせる。残りの幅に入る分だけ、メモリの上限、`CORES`、通信量、CPUグラフの順に表示する
- `NET`は、コンテナの受信と送信を合わせた速度。`--network host`のコンテナではDockerが通信量を返さないため、`-`になる
- 高さは8行がおすすめ（一覧が6行、ホストは負荷とディスク使用量まで表示）。10行以上では、グラフも2段以上の高さになる
- 操作していない間は、CPU使用率が最も高いコンテナのプロセスを表示する。カーソルを動かすとそのコンテナに固定し、`Esc`で自動に戻る
- `unhealthy`・再起動中・異常終了（1日程度以内）のコンテナと、Dockerへの接続エラーを赤で知らせる。終了コード137と143は`docker stop`でも発生するため対象外

[herdr](https://github.com/herdrdev/herdr)では、次のように下部にペインを作り、その中で`mktop`を起動する。

```sh
herdr pane split --current --direction down --ratio 0.8
```

## コンテナ内での実行

`docker.sock`をマウントする。ホストのプロセスとネットワークも見るには、`--pid=host`と`--net=host`を付ける。`--pid=host`を付けると、コンテナ内からホストのプロセスにシグナルを送れるようになる。

macOSでは、Dockerが動くVMの値が表示される。Mac本体を監視するには、macOS上でmktopを実行する。

## キー操作

| 対象 | キー | 動作 |
| --- | --- | --- |
| 全体 | `Tab` / `Shift+Tab` | パネルの移動 |
| 全体 | `e` | パネルの拡大 |
| 全体 | `+` / `-` | グラフの時間幅 |
| 全体 | `f` | 表示の一時停止 |
| 全体 | `t` | プロセスのツリー表示 |
| 全体 | `Esc` | 絞り込み・拡大・連動の解除 |
| 全体 | `?` / `q` | ヘルプ / 終了 |
| 一覧 | `/` | 絞り込み |
| 一覧 | `c` `m` `n` | CPU・メモリ・名前（プロセスはコマンド）で並び替え（再度押すと逆順） |
| コンテナ | `↑` `↓` | コンテナの移動（プロセスとグラフも切り替わる） |
| コンテナ | `Enter` | 連動の切り替え |
| コンテナ | `l` | ログ |
| コンテナ | `s` `r` `D` | 起動/停止・再起動・削除 |
| コンテナ | `a` `u` | 停止中も表示・作成日時で並び替え |
| プロセス | `Enter` | コマンドの全文を表示 |
| プロセス | `x` / `X` | SIGTERM / SIGKILL |
| プロセス | `p` `u` | PID・稼働時間で並び替え |

停止・再起動・削除とシグナル送信は、確認してから実行する。

## 制約

- プロセスとコンテナの対応はcgroupから判定するため、mktopとDockerデーモンが同じLinux上にあるときだけ分かる。macOS、リモートホスト、開発コンテナの中から見た他のコンテナなどでは、連動時のプロセス一覧を`docker top`の結果で代用する（シグナルは送れない）。mktopが動いているコンテナ自身は直接読む
- DockerホストのpsがBusyBoxのとき（Rancher Desktopなど）は、`docker top`で使用率を取れないため、累計CPU時間の約10秒間の差分から計算する。約10%刻みの粗い値で、`~`付きは起動してからの平均
- コンテナの使用量は3秒ごとに取得する（SSH接続では、Dockerが1秒ごとに送る値を受信する）
- コンテナのCPU%は`docker stats`と同じく1コアで100%。グラフに重ねるときは、そのDockerホスト全体を100%として換算する。グラフの見出しには「使用中のコア数/全コア数」も表示する
- コンテナに割り当てたコア数は、監視を始めたときの値を使う。`docker update`での変更は、コンテナかmktopの再起動後に反映する

## 開発

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`Cargo.toml`のバージョンを上げて`main`にマージすると、各環境のバイナリをビルドし、すべて成功したときだけ新しい版として公開する。

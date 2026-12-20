# IA2 0.4.0{revision}

[中文](#中文) · [English](#english) · [日本語](#日本語)

## 中文

旧版 Modbus 工程请先在副本上核对。曾把通道改成只读再改回可写，或切换过寄存器类型的用户，请在 Tune 中对照备份检查 Stop / Trip failsafe、写入死区、量程和位号。旧版可能在保存时清除这些设置。已经丢失的值无法通过升级恢复。

升级或回退后若仍用原网址，先保存草稿，再忽略浏览器缓存重新加载 IDE 和 HMI，或用新的隐私窗口打开。

首次采集成功前，_healthy 为 FALSE，_poll_age_ms（DINT）为 2147483647。普通测量值可能仍是初值或保留值。使用测量值前请同时检查通信状态和数据年龄。

解压到可写目录，进入解压后的文件夹，执行 `./start-local.sh`。打开终端显示的本机网址。macOS 也可双击 `open-local.command`。终端按 Ctrl+C 停止服务。macOS 包未经 Apple 公证。

首次启动会在 `state/` 下建立两份可编辑的离线示例。点 **native_writes → Tasks → Run project**，在 **Monitor** 搜索 `Tick`。同一个程序的两个实例分别每 10 毫秒和 200 毫秒运行一次。点 **Stop project** 结束。

启动器只监听本机随机端口，关闭演示 Modbus 从站。设置和默认新建工程保存在 `state/` 中，删除或替换安装目录前请备份。通过 **Open project** 打开的外部工程会直接修改原文件。升级时请保留旧版、工程和 RETAIN 检查点的副本。

## English

Before running an older Modbus project, check a copy against your backup. If you switched an output to read-only and back or changed register types, open Tune and verify Stop / Trip failsafe, write deadband, scaling and bit number. Earlier builds could discard these settings on save. An upgrade cannot recover lost values.

If you reuse the same URL after an upgrade or rollback, save your drafts and reload the IDE and HMI with the browser cache bypassed, or open a new private window.

Until the first complete poll, _healthy is FALSE and _poll_age_ms (DINT) is 2147483647. Measurements can still contain initial or retained values. Check both health and age before using them.

Extract to a writable folder, open it in a terminal and run `./start-local.sh`. Open the local URL printed in the terminal. On macOS you can also double-click `open-local.command`. Press Ctrl+C to stop the server. The macOS package is not notarized by Apple.

On first launch, IA2 copies two offline projects into `state/`. Select **native_writes → Tasks → Run project**, then search for `Tick` in **Monitor**. Two instances of the same program run at 10 ms and 200 ms. Select **Stop project** to end the run.

The launcher binds to a random loopback port and disables the demo Modbus slave. Back up `state/` before replacing this directory. It holds settings and projects created at the default location. **Open project** edits external projects in place. Keep a copy of the previous binaries, projects and RETAIN checkpoints when upgrading.

## 日本語

旧版の Modbus プロジェクトは、実行前にコピーをバックアップと照合してください。出力を読み取り専用にしてから書き込み可能に戻した場合やレジスター型を切り替えた場合は、Tune で Stop / Trip failsafe、書き込みデッドバンド、スケーリング、ビット番号を確認してください。旧版では保存時にこれらの設定が消えることがありました。失われた値は更新しても復元できません。

更新やロールバック後も同じ URL を使う場合は、編集中の内容を保存してから、キャッシュを使わずに IDE と HMI を再読み込みするか、新しいプライベートウィンドウで開いてください。

初回のポーリングが成功するまで、_healthy は FALSE、_poll_age_ms（DINT）は 2147483647 です。測定値には初期値や保持値が残っている場合があります。使用前に通信状態と最終取得からの経過時間を確認してください。

書き込み可能な場所に展開し、展開したフォルダーで `./start-local.sh` を実行してください。端末に表示された URL をブラウザーで開きます。macOS では `open-local.command` をダブルクリックしても起動できます。Ctrl+C でサーバーを停止します。macOS 版は Apple の公証を受けていません。

初回起動時に、機器を使わずに試せるサンプルが 2 件、`state/` にコピーされます。**native_writes → Tasks → Run project** の順に選び、**Monitor** で `Tick` を検索してください。同じプログラムの 2 つのインスタンスが、10 ミリ秒と 200 ミリ秒の周期で動作します。**Stop project** で実行を終了します。

起動スクリプトはループバックの空きポートを使用し、デモ用の Modbus スレーブを起動しません。設定と既定の場所に作成したプロジェクトは `state/` に保存されます。フォルダーを入れ替える前にバックアップしてください。**Open project** で外部のプロジェクトを開くと元のファイルが編集されます。更新時には旧版、プロジェクト、RETAIN のチェックポイントのコピーを保管してください。

## 离线仿真 · Offline simulation · オフラインシミュレーション

```sh
./bin/cs sim run examples/native_writes/scenarios/pulse.toml --virtual \
  --project-dir examples/native_writes --watch left.Running,right.Tick
```

## 文件校验 · File checks · ファイルの検証

```sh
# macOS
shasum -a 256 -c SHA256SUMS
# Linux
sha256sum -c SHA256SUMS
```

[Release notes · 发布说明 · リリースノート](https://github.com/FREEZONEX/ia2/releases/tag/v0.4.0)
· [Source · 源码 · ソースコード](https://github.com/FREEZONEX/ia2/tree/{commit})

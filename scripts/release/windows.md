IA2 v0.4.0    Windows x64{revision}
中文 / English / 日本語

中文

旧版 Modbus 工程请先在副本上核对。曾把通道改成只读再改回可写，或切换过寄存器类型的用户，请在 Tune 中对照备份检查 Stop / Trip failsafe、写入死区、量程和位号。旧版可能在保存时清除这些设置。已经丢失的值无法通过升级恢复。

升级或回退后若仍用原网址，先保存草稿，再按 Ctrl+Shift+R 强制刷新 IDE 和 HMI，或用新的隐私窗口打开。旧版页面可能仍在浏览器缓存中。

首次采集成功前，_healthy 为 FALSE，_poll_age_ms（DINT）为 2147483647。普通测量值可能仍是初值或保留值。使用测量值前请同时检查通信状态和数据年龄。

配置 RTU 时，请在 Serial device 中填写 COM21 这样的端口名。COM21、com21 和 \\.\COM21 会被识别为同一端口。同一工程中的两个设备不能共用一个串口。

在资源管理器中选择“全部解压”，解压到可写目录。双击 IA2.exe。浏览器未自动打开时，复制窗口里的本机网址。运行期间请保持窗口打开。再次双击同一目录下的 IA2.exe 会打开已运行的服务。

首次启动会把两个离线示例复制到 state\projects。选择 native_writes → Tasks → Run project，在 Monitor 搜索 Tick，即可看到两个实例的计数。点击 Stop project 停止任务，按 Ctrl+C 退出 IA2。

默认只监听本机的空闲端口，内置 Modbus 演示从站已关闭。测试使用 Modbus TCP 软件从站。串口 RTU、实体 PLC 和硬实时性能未经验证。Windows 版的 EtherCAT 仅支持仿真。程序未经数字签名。

升级前请先退出 IA2，备份 state 文件夹、外部工程和 RETAIN 检查点。请把备份的 state 复制到新解压的目录，再启动新版。state 内的工程会随目录迁移，外部工程仍按原路径打开，保存时会修改原文件。

English

Before running an older Modbus project, check a copy against your backup. If you switched an output to read-only and back or changed register types, open Tune and verify Stop / Trip failsafe, write deadband, scaling and bit number. Earlier builds could discard these settings on save. An upgrade cannot recover lost values.

If you reuse the same URL after an upgrade or rollback, save your drafts and force a reload of the IDE and HMI with Ctrl+Shift+R, or open a new private window. The browser may still have a copy of an earlier build.

Until the first complete poll, _healthy is FALSE and _poll_age_ms (DINT) is 2147483647. Measurements can still contain initial or retained values. Check both health and age before using them.

For RTU, enter a port name such as COM21 in Serial device. IA2 treats COM21, com21 and \\.\COM21 as the same port. Two devices in a project cannot share a serial port.

Choose Extract All in File Explorer and select a writable folder. Double-click IA2.exe. If the browser does not open, copy the local URL from the console. Keep the console open while working. Launching IA2.exe again in the same folder opens the existing server.

First launch copies two offline examples to state\projects. Choose native_writes → Tasks → Run project. Search for Tick in Monitor to see the two instance counters. Use Stop project to stop the tasks and Ctrl+C in the console to quit IA2.

IA2 uses a free loopback port with the built-in Modbus demo slave disabled. Tests used a software Modbus TCP station. Serial RTU, physical PLCs and hard real-time performance remain unverified. EtherCAT on Windows supports simulation only. The executables are unsigned.

Exit IA2 before upgrading. Back up state, external projects and RETAIN checkpoints. Copy the saved state folder into the newly extracted directory before the first launch. Projects inside state move with it. External projects still open at their original paths and are edited in place.

日本語

旧版の Modbus プロジェクトは、実行前にコピーをバックアップと照合してください。出力を読み取り専用にしてから書き込み可能に戻した場合やレジスター型を切り替えた場合は、Tune で Stop / Trip failsafe、書き込みデッドバンド、スケーリング、ビット番号を確認してください。旧版では保存時にこれらの設定が消えることがありました。失われた値は更新しても復元できません。

更新やロールバック後も同じ URL を使う場合は、編集中の内容を保存してから Ctrl+Shift+R で IDE と HMI を再読み込みするか、新しいプライベートウィンドウで開いてください。ブラウザーに旧版のページが残っていることがあります。

初回のポーリングが成功するまで、_healthy は FALSE、_poll_age_ms（DINT）は 2147483647 です。測定値には初期値や保持値が残っている場合があります。使用前に通信状態と最終取得からの経過時間を確認してください。

RTU を設定する場合は Serial device に COM21 のようなポート名を入力します。COM21、com21、\\.\COM21 は同じポートとして扱われます。1 つのプロジェクトの複数の機器で同じシリアルポートは使用できません。

エクスプローラーで「すべて展開」を選び、書き込み可能なフォルダーに展開します。IA2.exe をダブルクリックしてください。ブラウザーが開かない場合は、コンソールに表示された URL を開きます。使用中はコンソールを閉じないでください。同じフォルダーで IA2.exe を再度起動すると、実行中のサーバーが開きます。

初回起動時に、機器なしで動作するサンプルを 2 件、state\projects にコピーします。native_writes → Tasks → Run project の順に選択し、Monitor で Tick を検索すると、2 つのインスタンスのカウンターが表示されます。Stop project でタスクを停止し、コンソールで Ctrl+C を押して IA2 を終了します。

ローカルの空きポートを使用し、内蔵の Modbus デモスレーブは起動しません。Modbus TCP はソフトウェアの模擬機器で検証しました。シリアル RTU、PLC 実機、ハードリアルタイム性能は未検証です。Windows 版の EtherCAT はシミュレーション専用です。実行ファイルは未署名です。

更新前に IA2 を終了し、state フォルダー、外部プロジェクト、RETAIN チェックポイントをバックアップしてください。新しいバージョンの初回起動前に、保存した state フォルダーを新しい展開先にコピーします。state 内のプロジェクトは一緒に移動します。外部プロジェクトは元のパスで開き、元のファイルを直接編集します。

PowerShell    离线仿真 / Offline simulation / オフラインシミュレーション

.\bin\cs.exe sim run .\examples\native_writes\scenarios\pulse.toml --virtual --project-dir .\examples\native_writes --watch left.Running,right.Tick

PowerShell    文件校验 / File verification / ファイルの検証

Get-Content -Encoding UTF8 -LiteralPath .\SHA256SUMS | ForEach-Object {
    $hash, $path = $_ -split '  ', 2
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path -ErrorAction Stop).Hash -ne $hash) { throw $path }
}

源码 / Source / ソースコード
https://github.com/FREEZONEX/ia2/tree/{commit}

发布说明 / Release notes / リリースノート
https://github.com/FREEZONEX/ia2/releases/tag/v0.4.0

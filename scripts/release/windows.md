IA2 v0.4.0    Windows x64{revision}
中文 / English / 日本語

中文

在资源管理器中选择“全部解压”，解压到可写目录。双击 IA2.exe。浏览器未自动打开时，复制窗口里的本机网址。运行期间请保持窗口打开。再次双击同一目录下的 IA2.exe 会打开已运行的服务。

首次启动会把两个离线示例复制到 state\projects。选择 native_writes → Tasks → Run project，在 Monitor 搜索 Tick，即可看到两个实例的计数。点击 Stop project 停止任务，按 Ctrl+C 退出 IA2。

默认只监听本机的空闲端口，内置 Modbus 演示从站已关闭。测试使用 Modbus TCP 软件从站。串口 RTU、实体 PLC 和硬实时性能未经验证。Windows 版的 EtherCAT 仅支持仿真。程序未经数字签名。

升级前请先退出 IA2，备份 state 文件夹、外部工程和 RETAIN 检查点。请把备份的 state 复制到新解压的目录，再启动新版。state 内的工程会随目录迁移，外部工程仍按原路径打开，保存时会修改原文件。

English

Choose Extract All in File Explorer and select a writable folder. Double-click IA2.exe. If the browser does not open, copy the local URL from the console. Keep the console open while working. Launching IA2.exe again in the same folder opens the existing server.

First launch copies two offline examples to state\projects. Choose native_writes → Tasks → Run project. Search for Tick in Monitor to see the two instance counters. Use Stop project to stop the tasks and Ctrl+C in the console to quit IA2.

IA2 uses a free loopback port with the built-in Modbus demo slave disabled. Tests used a software Modbus TCP station. Serial RTU, physical PLCs and hard real-time performance remain unverified. EtherCAT on Windows supports simulation only. The executables are unsigned.

Exit IA2 before upgrading. Back up state, external projects and RETAIN checkpoints. Copy the saved state folder into the newly extracted directory before the first launch. Projects inside state move with it. External projects still open at their original paths and are edited in place.

日本語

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

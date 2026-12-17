// Exercise the installed WebSocket bridge and its private stdio child.
// Send a burst of edits and requests, so a stale answer cannot pass by timing.
import assert from 'node:assert/strict'
import { deferred } from './acceptance-browser.mjs'

// An exception in a later WebSocket callback escapes the initial
// evaluate() promise. Report that exception before a protocol timeout.
async function runSession(page, script, input) {
  const error = deferred()
  page.once('pageerror', error.reject)
  try {
    return await Promise.race([page.evaluate(script, input), error.promise])
  } finally {
    page.off('pageerror', error.reject)
  }
}

export async function checkLanguageService(page) {
  const program = 'file:///probe.st'
  const types = 'file:///types.st'
  // Each group has three breaks. The emoji occupies two UTF-16 units.
  const breaks = ' \r\n\n\r'.repeat(256)
  const declaration = '(* ' + '海🎈µ'.repeat(192) + ' *) PROGRAM Dense VAR '
  const packets = await runSession(page, ({ program, types, breaks, declaration }) => new Promise((resolve, reject) => {
    const ws = new WebSocket('ws://' + location.host + '/api/lsp')
    const timeout = setTimeout(() => { ws.close(); reject(new Error('LSP timeout')) }, 8000)
    const send = (method, params, id) => ws.send(JSON.stringify({ jsonrpc: '2.0', method, params, id }))
    const open = (uri, text) => send('textDocument/didOpen',
      { textDocument: { uri, text, languageId: 'st', version: 1 } })
    const edit = (uri, version, text) => send('textDocument/didChange',
      { textDocument: { uri, version }, contentChanges: [{ text }] })
    const ask = (id, method, line, character, includeDeclaration = false) => send(
      'textDocument/' + method, { textDocument: { uri: program }, position: { line, character },
        context: { includeDeclaration } }, id)
    const text = 'PROGRAM Main\r\nVAR Level : DINT; END_VAR\r\n(* 海 🎈 *) LeveI := 1;\r\nEND_PROGRAM'
    const main = `PROGRAM Main
VAR Item : Sensor; Level : BOOL; temp : DINT; shade : Hue; END_VAR
(* 中 🎈 *) Item(Sample := 3, Result => temp);
level := Item.list[1].Level > 0;
shade := Hue#Bright;
END_PROGRAM`
    const library = `TYPE Packet : STRUCT Level : DINT; END_STRUCT;
Hue : (Dark, Bright); END_TYPE
FUNCTION_BLOCK Sensor
VAR_INPUT Sample : DINT; END_VAR
VAR_OUTPUT Result : DINT; list : ARRAY[0..1] OF Packet; END_VAR
list[1].Level := Sample; // sensor
Result := list[1].Level;
END_FUNCTION_BLOCK`.replaceAll('\n', '\r')
    const received = []
    ws.onopen = () => send('initialize', { capabilities: {} }, 'init')
    ws.onmessage = event => {
      const packet = JSON.parse(event.data)
      if (packet.error) { reject(new Error(packet.error.message)); ws.close(); return }
      received.push(packet)
      if (packet.id === 'init') {
        send('initialized', {})
        open(program, text)
        edit(program, 2, text.replace('LeveI', 'level'))
        edit(program, 1, text)
        for (const method of ['definition', 'hover', 'completion', 'documentSymbol']) {
          ask(method, method, 2, 12)
        }
        edit(program, 3, main)
        open(types, library)
        ask('local', 'hover', 3, 1)
        ask('field', 'hover', 3, 23)
        ask('input', 'definition', 2, 17)
        ask('output', 'definition', 2, 30)
        ask('type', 'definition', 4, 10)
        ask('separator', 'definition', 4, 12)
        ask('variant', 'definition', 4, 14)
        ask('uses', 'references', 3, 23)
        ask('all', 'references', 3, 23, true)
        ask('highlights', 'documentHighlight', 3, 23)
        edit(types, 2, library.replaceAll('Level', 'Depth'))
        ask('broken', 'definition', 3, 23)
        edit(types, 3, library)
        ask('restored', 'definition', 3, 23)
        send('textDocument/didClose', { textDocument: { uri: types } })
        ask('closed', 'definition', 3, 23)
        // Do not let the diagnostic budget hide a failure in a later
        // file. Reopening its URI also restarts that version sequence.
        edit(program, 4, Array.from({ length: 66 }, (_, i) =>
          `FUNCTION F${i} : DINT F${i} := missing; END_FUNCTION`).join('\n'))
        open(types, 'PROGRAM Late y := 1; END_PROGRAM')
        const prefix = '(*' + 'x'.repeat(253) + '🎈 (* 注 *) *) PROGRAM A VAR n : INT; END_VAR '
        edit(program, 5, prefix + 'n := 1; END_PROGRAM')
        ask('cross-boundary', 'definition', 0, prefix.length)
        edit(types, 2, 'PROGRAM Late END_PROGRAM')
        const dense = declaration + 'depth : DINT; END_VAR '
        edit(program, 6, breaks + dense + 'depth := 7; END_PROGRAM')
        ask('dense', 'definition', 768, dense.length)
        ask('half-surrogate', 'completion', 768, '(* 海'.length + 1)
        // End a 16-byte word with CR, cross the sparse line limit, then
        // resolve a symbol on the final mixed-width line after another edit.
        const gap = ' '.repeat(15) + '\r\n'
        edit(program, 7, gap.repeat(65537) + dense + 'depth := 8; END_PROGRAM')
        ask('long', 'definition', 65537, dense.length)
        send('shutdown', null, 'done')
      } else if (packet.id === 'done') {
        send('exit', null)
        clearTimeout(timeout)
        resolve(received)
        ws.close()
      }
    }
    ws.onclose = () => { clearTimeout(timeout); reject(new Error('early LSP close')) }
  }), { program, types, breaks, declaration })

  const result = id => packets.find(p => p.id === id).result
  const reports = packets.filter(p => p.method === 'textDocument/publishDiagnostics').map(p => p.params)
  assert.deepEqual(reports.slice(0, 11).map(p => [p.uri, p.version, p.diagnostics.map(d => d.code)]), [
    [program, 1, ['P4007']], [program, 2, []], [program, 3, ['P2008']],
    [types, 1, []], [program, 3, []], [types, 2, []], [program, 3, ['P4007']],
    [types, 3, []], [program, 3, []], [types, undefined, []], [program, 3, ['P2008']],
  ])
  assert.deepEqual(reports.slice(11).map(p => [p.uri, p.version, p.diagnostics.map(d => d.code)]), [
    [program, 4, [...Array(64).fill('P4007'), 'P9002']], [types, 1, ['P4007']],
    [program, 5, []], [types, 2, []], [program, 6, []], [program, 7, []],
  ])
  assert.deepEqual(result('dense').range.start, { line: 768, character: declaration.length })
  assert.deepEqual(result('long').range.start, { line: 65537, character: declaration.length })
  assert.equal(result('half-surrogate'), null)
  assert.equal(result('cross-boundary').range.start.character,
    ('(*' + 'x'.repeat(253) + '🎈 (* 注 *) *) PROGRAM A VAR ').length)
  assert.equal(result('init').capabilities.positionEncoding, 'utf-16')
  assert.deepEqual(reports[0].diagnostics[0].range.start, { line: 2, character: 11 })
  assert.deepEqual(result('definition').range.start, { line: 1, character: 4 })
  for (const name of ['hover', 'completion', 'documentSymbol']) {
    assert.ok(JSON.stringify(result(name)).includes('Level'))
  }
  assert.match(result('local').contents.value, /local BOOL/)
  assert.match(result('field').contents.value, /field DINT/)
  for (const [id, line, character] of [
    ['input', 3, 10], ['output', 4, 11], ['type', 1, 0], ['variant', 1, 13], ['restored', 0, 21],
  ]) {
    assert.equal(result(id).uri, types)
    assert.deepEqual(result(id).range.start, { line, character })
  }
  for (const id of ['separator', 'broken', 'closed']) assert.equal(result(id), null)
  assert.deepEqual(result('all').map(v => [v.uri, v.range.start.line]),
    [[program, 3], [types, 0], [types, 5], [types, 6]])
  assert.deepEqual(result('uses'), result('all').filter(v => v.range.start.line !== 0))
  assert.deepEqual(result('highlights'), [{ range: result('field').range }])
}

// The selected project's files enter through the server's read gate.
// A client can temporarily shadow a saved file without mutating it.
export async function checkSavedWorkspace(page, project, path, source) {
  const endpoint = '/api/lsp?project=' + encodeURIComponent(project)
  const uri = 'file:///' + path.split('/').map(encodeURIComponent).join('/') + '.st'
  const headers = { 'X-IA2-Project': project }
  const disk = await page.request.get(new URL('/api/pous/' + encodeURIComponent(path), page.url()).href, { headers })
  assert.equal(disk.status(), 200)
  const etag = disk.headers().etag
  assert.match(etag, /^"[0-9a-f]{64}"$/)
  const trace = await runSession(page, ({ endpoint, uri, source }) => new Promise((resolve, reject) => {
    const socket = new WebSocket('ws://' + location.host + endpoint)
    const timeout = setTimeout(() => { socket.close(); reject(new Error('saved workspace timeout')) }, 15000)
    const send = (method, params, id) => socket.send(JSON.stringify({ jsonrpc: '2.0', method, params, id }))
    const main = 'file:///main.st'
    const open = (uri, text) => send('textDocument/didOpen', { textDocument: { uri, text, version: 1 } })
    const update = (version, text, target = uri) => send('textDocument/didChange',
      { textDocument: { uri: target, version }, contentChanges: [{ text }] })
    const close = uri => send('textDocument/didClose', { textDocument: { uri } })
    const definition = id => send('textDocument/definition',
      { textDocument: { uri: main }, position: { line: 1, character: 6 } }, id)
    const replies = {}
    const reports = []
    const conflict = 'file:///conflict.st'
    let related
    socket.onopen = () => send('initialize', { capabilities: {} }, 'init')
    socket.onmessage = event => {
      const message = JSON.parse(event.data)
      if (message.error) { reject(new Error(message.error.message)); socket.close(); return }
      if (message.method === 'textDocument/publishDiagnostics') {
        const { uri, version, diagnostics } = message.params
        reports.push([uri, version ?? null, diagnostics.map(d => d.code)])
        if (uri === conflict && version === 1) related = diagnostics[0]?.relatedInformation[0]?.location
      }
      if (message.id === 'init') {
        send('initialized', {})
        open(main, 'PROGRAM Caller VAR x:REAL; END_VAR\nx := TankLimit(1.0);\nEND_PROGRAM')
        definition('saved')
        update(2, 'PROGRAM Caller VAR x:REAL; END_VAR\nx := TankLimit(2.0);\nEND_PROGRAM', main)
        definition('edited')
        open(conflict, source.replaceAll('TankLimit', 'tanklimit'))
        definition('ambiguous')
        update(2, source.replaceAll('TankLimit', 'OtherLimit'), conflict)
        definition('unique')
        close(conflict)
        open(uri, '\n\n' + source)
        definition('overlay')
        update(2, ' '.repeat(8 * 1024 * 1024 + 1))
        definition('refused')
        update(2, source)
        definition('stale')
        update(3, '\n' + source)
        definition('recovered')
        update(4, source.replace(':= n;', ':= unknown;'))
        update(5, source)
        close(uri)
        definition('restored')
        // A rejected overlay hides the saved definition without taking
        // an editing slot from the other 64 documents.
        for (let i = 0; i < 63; ++i) open(`file:///area${i}.st`, `PROGRAM Area${i} END_PROGRAM`)
        open(uri, source)
        definition('full')
        update(3, 'PROGRAM Caller END_PROGRAM', main)
        close('file:///area0.st')
        update(2, source)
        update(4, 'PROGRAM Caller VAR x:REAL; END_VAR\nx := TankLimit(3.0);\nEND_PROGRAM', main)
        definition('admitted')
        send('shutdown', null, 'done')
      } else if (message.id === 'done') {
        send('exit', null)
        clearTimeout(timeout)
        resolve({ replies, reports, related, conflict, main })
        socket.close()
      } else if (message.id != null) replies[message.id] = message.result
    }
    socket.onclose = ev => { clearTimeout(timeout); reject(new Error('unexpected LSP close ' + ev.code)) }
  }), { endpoint, uri, source })
  const { replies, reports } = trace
  assert.equal(replies.saved.uri, uri)
  assert.equal(replies.saved.ia2Version, etag)
  assert.equal(replies.saved.range.start.line, 0)
  assert.deepEqual(replies.edited, replies.saved)
  assert.equal(replies.ambiguous, null)
  assert.deepEqual(trace.related, replies.saved)
  assert.deepEqual(replies.unique, replies.saved)
  assert.equal(replies.overlay.ia2Version, undefined)
  assert.equal(replies.overlay.range.start.line, 2)
  assert.equal(replies.refused, null)
  assert.equal(replies.stale, null)
  assert.equal(replies.recovered.range.start.line, 1)
  assert.deepEqual(replies.restored, replies.saved)
  assert.equal(replies.full, null)
  assert.equal(replies.admitted.uri, uri)
  assert.equal(replies.admitted.ia2Version, undefined)
  const diagnostics = target => reports.filter(([name]) => name === target).map(([, v, codes]) => [v, codes])
  assert.deepEqual(diagnostics(trace.conflict), [[1, ['P4013']], [2, []], [null, []]])
  assert.deepEqual(diagnostics(uri), [
    [1, []], [2, ['P9001']], [3, []], [4, ['P4007']], [5, []], [null, []],
    [1, ['P9001']], [2, []],
  ])
  assert.deepEqual(diagnostics(trace.main), [
    [1, []], [2, []], [2, ['P4013']], [2, []], [2, ['P4012']], [2, []],
    [2, ['P4007']], [2, []], [2, ['P4012']], [3, []], [4, []],
  ])
  const refused = await runSession(page, () => new Promise(resolve => {
    const socket = new WebSocket('ws://' + location.host + '/api/lsp?project=closed')
    socket.onclose = ev => resolve(ev.code)
  }))
  assert.equal(refused, 1008)
  console.log('LSP project selection, ETags, unsaved overlays, refused edits and restoration verified.')
}

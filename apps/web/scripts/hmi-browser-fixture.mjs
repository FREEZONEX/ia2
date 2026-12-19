// Loopback services for the shared HMI journey. The gateway changes only SSE;
// document edits, status, writes, readback, and static assets use the real binaries.
import assert from 'node:assert/strict'
import { deferred } from './acceptance-browser.mjs'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { createServer, request } from 'node:http'
import { createInterface } from 'node:readline'
import { setTimeout as delay } from 'node:timers/promises'

export async function startBackend(binary, args, options, resources) {
  const child = spawn(binary, args, {
    cwd: options.cwd,
    env: { ...process.env, ...options.env, IA2_PRINT_LISTEN_ADDR: '1' },
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  const closed = once(child, 'close')
  closed.catch(() => {}) // The startup or cleanup code below reports this failure.
  resources.push(async () => {
    child.kill()
    if (await Promise.race([closed.then(() => true), delay(2500, false, { ref: false })])) return
    child.kill('SIGKILL')
    await closed
    throw new Error(`${binary} did not stop within the cleanup budget`)
  })
  const lines = createInterface({ input: child.stdout, signal: AbortSignal.timeout(15_000) })
  for await (const line of lines) {
    console.log(line)
    const address = /^IA2_LISTEN_ADDR=(127\.0\.0\.1:\d+)$/.exec(line)
    if (address) {
      child.stdout.resume()
      return `http://${address[1]}`
    }
  }
  throw new Error(`${binary} did not publish a loopback address`)
}

export async function streamGateway(upstream, entry, resources) {
  const path = entry === 'ide' ? '/api/events' : '/events'
  const statusPath = entry === 'ide' ? '/api/runtime/status' : '/status'
  const streams = new Set()
  const assets = []
  let projectSnapshot = snapshot => snapshot
  let muted = false
  let heldStatus = null
  const server = createServer((req, res) => {
    const target = new URL(req.url, upstream)
    // This test gateway edits full SSE records as UTF-8. Pass all other
    // responses through with the browser's original content negotiation.
    const headers = { ...req.headers }
    if (target.pathname === path) {
      target.searchParams.delete('delta')
      headers['accept-encoding'] = 'identity'
    }
    const hold = target.pathname === statusPath ? heldStatus : null
    const forward = request(target, { method: req.method, headers }, reply => {
      reply.on('error', () => res.destroy())
      // A worker can exit as soon as the editor unmounts, before the
      // browser debugger retrieves its body. Hash each actual response
      // as it passes through, including repeat loads of the same URL.
      if (/\.(?:js|css)$/.test(target.pathname)) {
        const asset = { file: target.pathname.slice(1), status: reply.statusCode }
        assets.push(asset)
        if (reply.statusCode === 200) {
          const digest = createHash('sha256')
          reply.on('data', chunk => digest.update(chunk))
          reply.once('end', () => { asset.served = digest.digest('hex') })
        }
      }
      if (hold) {
        hold.statusRequests.push(reply.statusCode)
        hold.acknowledge()
        void hold.released.then(() => {
          if (res.destroyed) return
          res.writeHead(reply.statusCode, reply.headers)
          reply.pipe(res)
        })
        return
      }
      res.writeHead(reply.statusCode, reply.headers)
      if (target.pathname !== path || reply.statusCode !== 200) {
        reply.pipe(res)
        return
      }
      streams.add(res)
      res.write('retry: 300\n\n')
      let pending = ''
      reply.setEncoding('utf8')
      reply.on('data', chunk => {
        pending += chunk
        const frames = pending.split('\n\n')
        pending = frames.pop()
        for (const frame of frames) {
          const line = frame.split('\n').find(row => row.startsWith('data:'))
          if (!line) {
            res.write(frame + '\n\n')
            continue
          }
          const event = JSON.parse(line.slice(5))
          if (entry === 'ide' && event.type !== 'snapshot') {
            res.write(frame + '\n\n')
            continue
          }
          if (muted) continue
          const snapshot = projectSnapshot(entry === 'ide' ? event.data : event)
          const payload = entry === 'ide' ? { ...event, data: snapshot } : snapshot
          res.write(`data: ${JSON.stringify(payload)}\n\n`)
        }
      })
      reply.on('end', () => res.end())
    })
    forward.on('error', error => {
      if (res.destroyed) return
      if (!res.headersSent) res.writeHead(502)
      res.end(error.message)
    })
    res.on('close', () => {
      streams.delete(res)
      forward.destroy()
    })
    req.pipe(forward)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  resources.push(async () => {
    const closed = once(server, 'close')
    server.close()
    server.closeAllConnections()
    await closed
  })
  return {
    assets,
    origin: `http://127.0.0.1:${server.address().port}`,
    setSnapshot: adapt => { projectSnapshot = adapt },
    mute: value => { muted = value },
    disconnect() {
      assert.ok(streams.size > 0, `${entry} has no open SSE stream`)
      for (const stream of streams) stream.destroy()
    },
    // Hold actual running-status replies across an observable UI/feed change.
    holdStatus() {
      assert.equal(heldStatus, null, 'Only one status hold can be active')
      const { promise: captured, resolve: acknowledge } = deferred()
      const { promise: released, resolve: release } = deferred()
      const statusRequests = []
      heldStatus = { statusRequests, acknowledge, released }
      return {
        captured,
        statusRequests,
        finish() {
          heldStatus = null
          release()
        },
      }
    },
  }
}

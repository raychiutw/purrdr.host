#!/usr/bin/env node
// 終端機延遲量測的用戶端(raychiutw/purrdr.host#198):像 app 一樣接上主機服務的 WebSocket,
// 開 Pane 終端機(pane.terminal.open),送 N 次按鍵(pane.terminal.input),量「送出輸入」到「收到含回顯字元的
// pane.terminal.frame」的時間，輸出 p50／p95。只用 Node 內建模組(WebSocket 自己做 framing,才能跑在 SSH 的 stdin／stdout 上)。
//
//   measure --transport tcp|tls|ssh --token-file <檔> --pane <pane id> [選項] [-- <ssh 指令…>]
//       tcp:ws://<host>:<port>/v1/ws;tls:wss://(--ca 指定信任的憑證、--servername);
//       ssh:執行 `--` 之後的指令(例如 ssh … purrdr-host-service bridge --port <埠>),WebSocket 跑在它的 stdin／stdout。
//       選項:--host(預設 127.0.0.1)--port --ca --servername --samples(預設 100)--warmup(預設 5)
//             --interval-ms(兩次按鍵之間的間隔，預設 100)--timeout-ms(單次等回顯的上限，預設 3000)--label
//             --columns(預設 80)--rows(預設 24)
//       stdout 最後一行是一個 JSON 物件(label、樣本數、p50／p95 等，單位 ms);進度寫 stderr。
//   tls-proxy --listen-port <埠> --target-port <埠> --cert <檔> --key <檔>
//       在 127.0.0.1 做 TLS 終止，轉到 127.0.0.1:<target-port>(本機模擬 Tailscale Serve 的 TLS 那一段)。
//   stats       stdin 讀一行一個數字，印出統計 JSON(測試用)。
//   selftest    WebSocket framing 與 ANSI 剝除的自我測試(測試用)。

import { spawn } from 'node:child_process';
import { randomBytes, createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import net from 'node:net';
import tls from 'node:tls';
import { performance } from 'node:perf_hooks';
import process from 'node:process';

const PROTOCOL_VERSION = 1;
const WEBSOCKET_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
// 回顯用的字元：每次輸入一個，量到回顯後以 backspace 刪掉。
const ECHO_CHARACTERS = 'abcdefghijkmnopqrstuvwxyz';

// ---------- 統計 ----------

/// nearest-rank 百分位數(p 為 0–100);空陣列回 null。
export function percentile(sorted, p) {
  if (sorted.length === 0) return null;
  const rank = Math.max(1, Math.ceil((p / 100) * sorted.length));
  return sorted[Math.min(rank, sorted.length) - 1];
}

const round = (value) => (value === null ? null : Math.round(value * 100) / 100);

export function summarize(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mean = sorted.length === 0 ? null : sorted.reduce((sum, value) => sum + value, 0) / sorted.length;
  return {
    count: sorted.length,
    p50_ms: round(percentile(sorted, 50)),
    p95_ms: round(percentile(sorted, 95)),
    min_ms: round(sorted[0] ?? null),
    max_ms: round(sorted.at(-1) ?? null),
    mean_ms: round(mean),
  };
}

// ---------- ANSI ----------

/// 去掉 ANSI 控制序列(CSI、OSC、DCS 等與單字元 ESC 序列)與 C0 控制字元，只留可見文字。
export function stripAnsi(text) {
  return text
    .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '')
    .replace(/\x1b[\]PX^_][\s\S]*?(?:\x07|\x1b\\)/g, '')
    .replace(/\x1b[ -/]*[0-~]/g, '')
    .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, '');
}

// ---------- WebSocket framing ----------

/// 用戶端送出的 frame 一律加遮罩(RFC 6455 §5.3)。
export function encodeFrame(opcode, payload, mask = randomBytes(4)) {
  const length = payload.length;
  let header;
  if (length < 126) {
    header = Buffer.from([0x80 | opcode, 0x80 | length]);
  } else if (length < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 0x80 | 126;
    header.writeUInt16BE(length, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 0x80 | 127;
    header.writeBigUInt64BE(BigInt(length), 2);
  }
  const masked = Buffer.alloc(length);
  for (let index = 0; index < length; index += 1) masked[index] = payload[index] ^ mask[index % 4];
  return Buffer.concat([header, mask, masked]);
}

/// 逐步解 frame;回傳 { frames: [{fin, opcode, payload}], rest }。伺服器送來的 frame 不加遮罩，但也接受有遮罩的(測試用)。
export function decodeFrames(buffer) {
  const frames = [];
  let offset = 0;
  while (buffer.length - offset >= 2) {
    const first = buffer[offset];
    const second = buffer[offset + 1];
    let length = second & 0x7f;
    let position = offset + 2;
    if (length === 126) {
      if (buffer.length - position < 2) break;
      length = buffer.readUInt16BE(position);
      position += 2;
    } else if (length === 127) {
      if (buffer.length - position < 8) break;
      length = Number(buffer.readBigUInt64BE(position));
      position += 8;
    }
    const masked = (second & 0x80) !== 0;
    const mask = masked ? buffer.subarray(position, position + 4) : null;
    if (masked) position += 4;
    if (buffer.length - position < length) break;
    let payload = buffer.subarray(position, position + length);
    if (mask) payload = Buffer.from(payload.map((byte, index) => byte ^ mask[index % 4]));
    frames.push({ fin: (first & 0x80) !== 0, opcode: first & 0x0f, payload: Buffer.from(payload) });
    offset = position + length;
  }
  return { frames, rest: buffer.subarray(offset) };
}

/// 在一條位元組通道(可寫的 output、可讀的 input)上跑 WebSocket 用戶端。
class WebSocketClient {
  constructor(input, output) {
    this.input = input;
    this.output = output;
    this.buffer = Buffer.alloc(0);
    this.fragments = [];
    this.onMessage = () => {};
    this.onClose = () => {};
  }

  handshake(token, host) {
    const key = randomBytes(16).toString('base64');
    const expected = createHash('sha1').update(key + WEBSOCKET_GUID).digest('base64');
    this.output.write(
      `GET /v1/ws HTTP/1.1\r\nHost: ${host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n` +
        `Sec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer ${token}\r\n\r\n`,
    );
    return new Promise((resolve, reject) => {
      let header = Buffer.alloc(0);
      const onData = (chunk) => {
        header = Buffer.concat([header, chunk]);
        const end = header.indexOf('\r\n\r\n');
        if (end < 0) return;
        this.input.off('data', onData);
        const text = header.subarray(0, end).toString('latin1');
        const status = text.split('\r\n')[0];
        if (!/^HTTP\/1\.1 101/.test(status)) return reject(new Error(`WebSocket 升級失敗:${status}`));
        const accept = /\r\nsec-websocket-accept:\s*(\S+)/i.exec(text)?.[1];
        if (accept !== expected) return reject(new Error('Sec-WebSocket-Accept 不符'));
        this.input.on('data', (data) => this.receive(data));
        this.input.on('end', () => this.onClose());
        const rest = header.subarray(end + 4);
        if (rest.length > 0) this.receive(rest);
        resolve();
      };
      this.input.on('data', onData);
      this.input.once('error', reject);
    });
  }

  receive(chunk) {
    const at = performance.now();
    this.buffer = Buffer.concat([this.buffer, chunk]);
    const { frames, rest } = decodeFrames(this.buffer);
    this.buffer = rest;
    for (const frame of frames) {
      if (frame.opcode === 0x9) {
        this.output.write(encodeFrame(0xa, frame.payload));
      } else if (frame.opcode === 0x8) {
        this.onClose(frame.payload.length >= 2 ? frame.payload.readUInt16BE(0) : null);
      } else if (frame.opcode === 0x1 || frame.opcode === 0x0) {
        this.fragments.push(frame.payload);
        if (frame.fin) {
          const text = Buffer.concat(this.fragments).toString('utf8');
          this.fragments = [];
          this.onMessage(JSON.parse(text), at);
        }
      }
    }
  }

  send(message) {
    this.output.write(encodeFrame(0x1, Buffer.from(JSON.stringify(message))));
  }

  close() {
    try {
      this.output.write(encodeFrame(0x8, Buffer.from([0x03, 0xe8])));
    } catch {
      // 通道已關閉。
    }
  }
}

// ---------- 參數 ----------

function parseArguments(argv) {
  const options = {};
  const rest = [];
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === '--') {
      rest.push(...argv.slice(index + 1));
      break;
    }
    if (!argument.startsWith('--')) throw new Error(`不認得的參數:${argument}`);
    const value = argv[index + 1];
    if (value === undefined) throw new Error(`${argument} 缺少值`);
    options[argument.slice(2)] = value;
    index += 1;
  }
  return { options, rest };
}

function integer(options, name, fallback) {
  const text = options[name] ?? String(fallback);
  if (!/^\d+$/.test(text)) throw new Error(`--${name} 要是非負整數:${text}`);
  return Number(text);
}

// ---------- 量測 ----------

function openChannel(transport, options, command) {
  const host = options.host ?? '127.0.0.1';
  if (transport === 'ssh') {
    if (command.length === 0) throw new Error('ssh 要在 -- 之後給指令');
    const child = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'inherit'] });
    return Promise.resolve({
      input: child.stdout,
      output: child.stdin,
      host: 'localhost',
      close: () => child.kill(),
      exited: new Promise((resolve) => child.on('exit', resolve)),
    });
  }
  const port = integer(options, 'port', 0);
  return new Promise((resolve, reject) => {
    const socket =
      transport === 'tls'
        ? tls.connect({ host, port, servername: options.servername ?? 'localhost', ca: options.ca ? readFileSync(options.ca) : undefined })
        : net.connect({ host, port });
    socket.setNoDelay(true);
    socket.once(transport === 'tls' ? 'secureConnect' : 'connect', () =>
      resolve({ input: socket, output: socket, host: `${host}:${port}`, close: () => socket.destroy(), exited: Promise.resolve() }),
    );
    socket.once('error', reject);
  });
}

const delay = (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds));

async function measure(argv) {
  const { options, rest } = parseArguments(argv);
  const transport = options.transport;
  if (!['tcp', 'tls', 'ssh'].includes(transport)) throw new Error('--transport 要是 tcp、tls 或 ssh');
  if (!options['token-file'] || !options.pane) throw new Error('需要 --token-file 與 --pane');
  const token = readFileSync(options['token-file'], 'utf8').trim();
  const samples = integer(options, 'samples', 100);
  const warmup = integer(options, 'warmup', 5);
  const interval = integer(options, 'interval-ms', 100);
  const timeout = integer(options, 'timeout-ms', 3000);
  const columns = integer(options, 'columns', 80);
  const rows = integer(options, 'rows', 24);
  const label = options.label ?? transport;

  const connectStarted = performance.now();
  const channel = await openChannel(transport, options, rest);
  const client = new WebSocketClient(channel.input, channel.output);
  await client.handshake(token, channel.host);

  // 等待中的條件：每則訊息進來時檢查。
  let waiter = null;
  let closed = false;
  const waitFor = (predicate, milliseconds) =>
    new Promise((resolve) => {
      const timer = setTimeout(() => {
        waiter = null;
        resolve(null);
      }, milliseconds);
      waiter = (message, at) => {
        if (!predicate(message, at)) return;
        clearTimeout(timer);
        waiter = null;
        resolve({ message, at });
      };
    });
  let lastFrameAt = performance.now();
  client.onMessage = (message, at) => {
    if (message.type === 'pane.terminal.frame') lastFrameAt = at;
    if (message.type === 'pane.terminal.closed' || message.type === 'error') process.stderr.write(`主機服務:${JSON.stringify(message)}\n`);
    waiter?.(message, at);
  };
  client.onClose = (code) => {
    closed = true;
    process.stderr.write(`連線關閉${code ? `(${code})` : ''}\n`);
  };

  const fail = (message) => {
    client.close();
    channel.close();
    throw new Error(message);
  };

  const welcomePromise = waitFor((message) => message.request_id === 'hello', 10000);
  client.send({ type: 'hello', request_id: 'hello', protocol_version: PROTOCOL_VERSION, app_version: '0.58.0' });
  const welcome = await welcomePromise;
  if (welcome?.message.type !== 'welcome') fail(`握手失敗:${JSON.stringify(welcome?.message ?? '逾時')}`);
  const connectMs = performance.now() - connectStarted;

  const stream = 'latency';
  const openedPromise = waitFor((message) => message.request_id === stream, 10000);
  client.send({ type: 'pane.terminal.open', request_id: stream, target: options.pane, columns, rows, takeover: true });
  const opened = await openedPromise;
  if (opened?.message.type !== 'pane.terminal.open.result') fail(`開 Pane 終端機失敗:${JSON.stringify(opened?.message ?? '逾時')}`);
  if (opened.message.read_only) fail('裝置是唯讀，不能送輸入');

  // 等畫面安靜下來(300ms 沒有新 frame)再開始。
  const settle = async (quietMs, limitMs) => {
    const deadline = performance.now() + limitMs;
    while (performance.now() < deadline && performance.now() - lastFrameAt < quietMs) await delay(20);
  };
  await settle(300, 5000);

  const frameOf = (message) => message.type === 'pane.terminal.frame' && message.stream_id === stream;
  const echoes = [];
  const firstFrames = [];
  let timeouts = 0;
  const total = warmup + samples;
  for (let index = 0; index < total && !closed; index += 1) {
    const character = ECHO_CHARACTERS[index % ECHO_CHARACTERS.length];
    let firstFrameAt = null;
    const echoPromise = waitFor((message, at) => {
      if (!frameOf(message)) return false;
      firstFrameAt ??= at;
      return stripAnsi(Buffer.from(message.bytes, 'base64').toString('utf8')).includes(character);
    }, timeout);
    const sentAt = performance.now();
    client.send({ type: 'pane.terminal.input', stream_id: stream, bytes: Buffer.from(character).toString('base64') });
    const echo = await echoPromise;
    if (index >= warmup) {
      if (echo) {
        echoes.push(echo.at - sentAt);
        if (firstFrameAt !== null) firstFrames.push(firstFrameAt - sentAt);
      } else {
        timeouts += 1;
      }
    }
    // 刪掉回顯的字元(不計時),等畫面安靜後再送下一個。
    const erased = waitFor(frameOf, timeout);
    client.send({ type: 'pane.terminal.input', stream_id: stream, bytes: Buffer.from([0x7f]).toString('base64') });
    await erased;
    await settle(30, 1000);
    await delay(interval);
    if ((index + 1) % 20 === 0) process.stderr.write(`${label}:${index + 1}/${total}\n`);
  }

  client.send({ type: 'pane.terminal.close', stream_id: stream });
  await delay(100);
  client.close();
  channel.close();
  await Promise.race([channel.exited, delay(2000)]);

  const result = {
    label,
    transport,
    samples_requested: samples,
    warmup,
    interval_ms: interval,
    timeouts,
    connect_ms: Math.round(connectMs * 100) / 100,
    host_service_version: welcome.message.host_service_version,
    herdr_version: welcome.message.herdr?.version ?? null,
    echo: summarize(echoes),
    first_frame: summarize(firstFrames),
  };
  process.stdout.write(
    `${label}:回顯 p50 ${result.echo.p50_ms} ms、p95 ${result.echo.p95_ms} ms(${result.echo.count} 筆，逾時 ${timeouts});連線＋握手 ${result.connect_ms} ms\n`,
  );
  process.stdout.write(`${JSON.stringify(result)}\n`);
  if (closed || result.echo.count === 0) process.exitCode = 1;
}

// ---------- TLS 終止 ----------

function tlsProxy(argv) {
  const { options } = parseArguments(argv);
  const listenPort = integer(options, 'listen-port', 0);
  const targetPort = integer(options, 'target-port', 0);
  const server = tls.createServer({ cert: readFileSync(options.cert), key: readFileSync(options.key) }, (client) => {
    client.setNoDelay(true);
    const upstream = net.connect({ host: '127.0.0.1', port: targetPort });
    upstream.setNoDelay(true);
    client.pipe(upstream).pipe(client);
    const destroy = () => {
      client.destroy();
      upstream.destroy();
    };
    client.on('error', destroy);
    upstream.on('error', destroy);
    client.on('close', destroy);
    upstream.on('close', destroy);
  });
  // 一直跑到被結束(量測腳本清理時以 pid 與指令列標記結束它)。
  server.listen(listenPort, '127.0.0.1', () => process.stderr.write(`TLS 終止:127.0.0.1:${listenPort} → 127.0.0.1:${targetPort}\n`));
}

// ---------- 測試用 ----------

async function stats() {
  // 以串流讀 stdin:管線是非阻塞時,readFileSync(0) 遇到暫時沒資料會丟 EAGAIN(purrdr.host#245)。
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  const values = Buffer.concat(chunks).toString('utf8')
    .split(/\s+/)
    .filter(Boolean)
    .map(Number);
  process.stdout.write(`${JSON.stringify(summarize(values))}\n`);
}

function selftest() {
  const failures = [];
  const check = (name, condition) => condition || failures.push(name);
  for (const length of [0, 5, 125, 126, 65535, 65536, 70000]) {
    const payload = randomBytes(length);
    const { frames, rest } = decodeFrames(encodeFrame(0x1, payload));
    check(`frame 來回 ${length} bytes`, frames.length === 1 && frames[0].payload.equals(payload) && frames[0].fin && rest.length === 0);
  }
  const encoded = encodeFrame(0x1, Buffer.from('hello'));
  const partial = decodeFrames(encoded.subarray(0, encoded.length - 1));
  check('不完整的 frame 留到下次', partial.frames.length === 0 && partial.rest.length === encoded.length - 1);
  check('剝除 CSI', stripAnsi('\x1b[?25h\x1b[1;5Hx\x1b[K') === 'x');
  check('剝除 OSC', stripAnsi('\x1b]0;title\x07y') === 'y');
  check('剝除 SGR 後不留字母', stripAnsi('\x1b[0m\x1b[38;2;1;2;3m') === '');
  check('退格不算回顯', !stripAnsi('\b\x1b[K').includes('a'));
  if (failures.length > 0) {
    process.stdout.write(`FAIL: ${failures.join('、')}\n`);
    process.exitCode = 1;
  } else {
    process.stdout.write('selftest ok\n');
  }
}

const [command, ...argv] = process.argv.slice(2);
try {
  if (command === 'measure') await measure(argv);
  else if (command === 'tls-proxy') tlsProxy(argv);
  else if (command === 'stats') await stats();
  else if (command === 'selftest') selftest();
  else {
    process.stderr.write('用法:terminal-latency-probe.mjs measure|tls-proxy|stats|selftest …(見檔案開頭說明)\n');
    process.exitCode = 2;
  }
} catch (error) {
  process.stderr.write(`${error.message}\n`);
  process.exitCode = 1;
}

/** 逐像素比对两张 PNG（无第三方依赖，自带 inflate 解码）。 */
import { readFileSync } from 'node:fs'
import { inflateSync } from 'node:zlib'

function decodePng(buf) {
  let p = 8
  let w = 0, h = 0, bitDepth = 0, colorType = 0
  const idat = []
  while (p < buf.length) {
    const len = buf.readUInt32BE(p)
    const type = buf.toString('ascii', p + 4, p + 8)
    const data = buf.subarray(p + 8, p + 8 + len)
    if (type === 'IHDR') {
      w = data.readUInt32BE(0); h = data.readUInt32BE(4)
      bitDepth = data[8]; colorType = data[9]
    } else if (type === 'IDAT') idat.push(data)
    else if (type === 'IEND') break
    p += 12 + len
  }
  if (bitDepth !== 8) throw new Error('仅支持 8 位深度，实际 ' + bitDepth)
  const channels = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 }[colorType]
  if (!channels) throw new Error('不支持的颜色类型 ' + colorType)
  const raw = inflateSync(Buffer.concat(idat))
  const stride = w * channels
  const out = Buffer.alloc(h * stride)
  let prev = Buffer.alloc(stride)
  for (let y = 0; y < h; y++) {
    const filter = raw[y * (stride + 1)]
    const line = Buffer.from(raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1)))
    for (let i = 0; i < stride; i++) {
      const a = i >= channels ? line[i - channels] : 0
      const b = prev[i]
      const c = i >= channels ? prev[i - channels] : 0
      let v = line[i]
      switch (filter) {
        case 0: break
        case 1: v += a; break
        case 2: v += b; break
        case 3: v += (a + b) >> 1; break
        case 4: {
          const pa = Math.abs(b - c), pb = Math.abs(a - c), pc = Math.abs(a + b - 2 * c)
          v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c
          break
        }
        default: throw new Error('未知过滤器 ' + filter)
      }
      line[i] = v & 0xff
    }
    line.copy(out, y * stride)
    prev = line
  }
  return { w, h, channels, data: out }
}

const [a, b] = process.argv.slice(2).map((f) => decodePng(readFileSync(f)))
if (a.w !== b.w || a.h !== b.h || a.channels !== b.channels) {
  console.log(JSON.stringify({ error: '尺寸/通道不同', a: [a.w, a.h, a.channels], b: [b.w, b.h, b.channels] }))
  process.exit(1)
}
const { w, h, channels, data: da } = a
const db = b.data
let diffPx = 0, maxDelta = 0
const rows = new Map()
for (let y = 0; y < h; y++) {
  for (let x = 0; x < w; x++) {
    const i = (y * w + x) * channels
    let d = 0
    for (let c = 0; c < Math.min(channels, 3); c++) d += Math.abs(da[i + c] - db[i + c])
    if (d > 0) {
      diffPx++
      if (d > maxDelta) maxDelta = d
      rows.set(y, (rows.get(y) || 0) + 1)
    }
  }
}
const topRows = [...rows.entries()].sort((x, y) => y[1] - x[1]).slice(0, 10)
console.log(JSON.stringify({
  size: `${w}x${h}`, total: w * h, diffPx, maxDelta,
  pct: ((diffPx / (w * h)) * 100).toFixed(4) + '%',
  diffRows: rows.size, topRows: topRows.map(([y, n]) => ({ y, n })),
}, null, 2))

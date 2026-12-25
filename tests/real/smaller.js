// The tests compare Electron's program with its download, and both are large. So
// empty the large files, and pack the rest as Electron's own download has it.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { crc32 } = require('zlib');
const { createHash } = require('crypto');

const electron = 'node_modules/electron';
const dist = path.join(electron, 'dist');
const cache = path.join(os.homedir(), '.cache/electron');

// Node's own list goes through links to folders.
function below(folder) {
  const entries = fs.readdirSync(path.join(dist, folder), { withFileTypes: true });
  return entries.flatMap((entry) => {
    const name = path.join(folder, entry.name);
    return entry.isDirectory() ? below(name) : [name];
  });
}

const parts = [];
const list = [];
let at = 0;
for (const name of below('').sort()) {
  const file = path.join(dist, name);
  const about = fs.lstatSync(file);
  if (about.isFile() && about.size > 1e6) {
    fs.truncateSync(file);
    fs.utimesSync(file, about.atime, about.mtime);
  }
  const link = about.isSymbolicLink();
  const data = link ? Buffer.from(fs.readlinkSync(file)) : fs.readFileSync(file);
  // Nothing is compressed. January 1, 1980 is the first date that a zip file has.
  const head = Buffer.alloc(26);
  head.writeUInt16LE(20, 0);
  head.writeUInt16LE(0x21, 8);
  head.writeUInt32LE(crc32(data), 10);
  head.writeUInt32LE(data.length, 14);
  head.writeUInt32LE(data.length, 18);
  head.writeUInt16LE(Buffer.byteLength(name), 22);
  const tail = Buffer.alloc(14);
  tail.writeUInt32LE((about.mode * 0x10000) >>> 0, 6);
  tail.writeUInt32LE(at, 10);
  const own = [Buffer.from('PK\x03\x04'), head, Buffer.from(name), data];
  // Made by version 2 on Unix, whose modes say which ones are links.
  list.push(Buffer.from('PK\x01\x02\x14\x03'), head, tail, Buffer.from(name));
  parts.push(...own);
  at += own.reduce((sum, part) => sum + part.length, 0);
}
const all = Buffer.concat(list);
const count = list.length / 4;
const end = Buffer.alloc(18);
end.writeUInt16LE(count, 4);
end.writeUInt16LE(count, 6);
end.writeUInt32LE(all.length, 8);
end.writeUInt32LE(at, 12);
const zip = Buffer.concat([...parts, all, Buffer.from('PK\x05\x06'), end]);

const [download] = fs.readdirSync(cache, { recursive: true }).filter((name) => name.endsWith('.zip'));
fs.writeFileSync(path.join(cache, download), zip);
const sums = path.join(electron, 'checksums.json');
const { atime, mtime } = fs.statSync(sums);
const known = JSON.parse(fs.readFileSync(sums));
known[path.basename(download)] = createHash('sha256').update(zip).digest('hex');
fs.writeFileSync(sums, JSON.stringify(known, null, 2));
fs.utimesSync(sums, atime, mtime);

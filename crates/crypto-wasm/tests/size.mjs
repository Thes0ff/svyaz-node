// Measure files separately, as served over HTTP. Node defaults to Brotli quality 11.
import {readFileSync} from 'node:fs';
import {gzipSync,brotliCompressSync} from 'node:zlib';
import {join} from 'node:path';
for (const dir of process.argv.slice(2)) {
  const sizes=[0,0,0];
  for(const name of ['messeger_crypto_bg.wasm','messeger_crypto.js']) {
    const bytes=readFileSync(join(dir,name));
    [bytes,gzipSync(bytes,{level:9}),brotliCompressSync(bytes)].forEach((b,i)=>sizes[i]+=b.length);
    console.log(name,bytes.length);
  }
  console.log(dir,{raw:sizes[0],gzip:sizes[1],brotli:sizes[2]});
}

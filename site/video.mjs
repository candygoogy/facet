/* Adapted from candygoogy/featherplay, site/worker (d8c5d49e).
MIT License

Copyright (c) 2026 candygoogy

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

// Static assets can ignore Range. Handle single ranges for video seeking and Safari.
// Invalid or multiple ranges fall back to the full file.
function byteRange(header, size) {
  if (!header) return null;
  const m = /^bytes=(\d*)-(\d*)$/.exec(header.trim());
  if (!m || (m[1] === "" && m[2] === "")) return null;
  if (m[1] === "") {
    // A suffix: the last n bytes.
    const n = Number(m[2]);
    if (n === 0) return "unsatisfiable";
    return { start: Math.max(0, size - n), end: size - 1 };
  }
  const start = Number(m[1]);
  const end = m[2] === "" ? size - 1 : Math.min(Number(m[2]), size - 1);
  if (start >= size) return "unsatisfiable";
  if (end < start) return null;
  return { start, end };
}

export default {
  async fetch(request, env) {
    const asset = await env.ASSETS.fetch(request);
    if ((request.method !== "GET" && request.method !== "HEAD") || asset.status !== 200) return asset;
    const headers = new Headers(asset.headers);
    headers.set("Accept-Ranges", "bytes");
    if (!headers.has("Cache-Control")) headers.set("Cache-Control", "public, max-age=3600, must-revalidate");
    // HEAD describes the whole file. Its empty body cannot be used to resolve byte ranges.
    if (request.method === "HEAD") return new Response(null, { status: 200, headers });
    const range = request.headers.get("Range");
    const ifRange = request.headers.get("If-Range");
    // No range, or one for another version of the file: the whole file.
    if (!range || (ifRange !== null && ifRange !== asset.headers.get("ETag"))) {
      return new Response(asset.body, { status: 200, headers });
    }
    const body = await asset.arrayBuffer();
    const size = body.byteLength;
    const r = byteRange(range, size);
    if (r === null) return new Response(body, { status: 200, headers });
    headers.delete("Content-Encoding");
    if (r === "unsatisfiable") {
      headers.set("Content-Range", `bytes */${size}`);
      headers.set("Content-Length", "0");
      return new Response(null, { status: 416, headers });
    }
    headers.set("Content-Range", `bytes ${r.start}-${r.end}/${size}`);
    headers.set("Content-Length", String(r.end - r.start + 1));
    return new Response(body.slice(r.start, r.end + 1), { status: 206, headers });
  },
};

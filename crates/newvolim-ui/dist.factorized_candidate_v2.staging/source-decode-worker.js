// Mechanical worker bootstrap. Scientific identities remain opaque authority strings produced
// and checked by Rust; this file only imports the generated Wasm module and transfers buffers.
let bindingsPromise = null;

async function bindings(moduleUrl) {
  if (!bindingsPromise) {
    bindingsPromise = import(moduleUrl).then(async module => {
      const wasmUrl = moduleUrl.replace(/\.js(?:\?.*)?$/, "_bg.wasm");
      await module.default({module_or_path: wasmUrl});
      return module;
    });
  }
  return bindingsPromise;
}

self.onmessage = async event => {
  const message = event.data;
  if (!message || message.kind !== "decode") return;
  try {
    const module = await bindings(message.moduleUrl);
    const decoded = module.decode_source_chunks_in_worker(
      new Uint8Array(message.buffer), message.expected
    );
    const transfer = [];
    for (const chunk of decoded.chunks) transfer.push(chunk.buffer);
    self.postMessage({
      kind: "ready",
      authority: message.authority,
      scalar: decoded.scalar,
      chunks: decoded.chunks,
      wireBytes: message.buffer.byteLength,
    }, transfer);
  } catch (error) {
    self.postMessage({
      kind: "failed",
      authority: message.authority,
      message: String(error),
    });
  }
};

interface ChunkWriter {
  write(chunk: Uint8Array, offset: number, length: number, position: null): Promise<{ bytesWritten: number }>;
}

export async function writeFileChunk(file: ChunkWriter, chunk: Uint8Array): Promise<void> {
  let offset = 0;
  while (offset < chunk.byteLength) {
    const { bytesWritten } = await file.write(chunk, offset, chunk.byteLength - offset, null);
    if (bytesWritten <= 0) throw new Error("file write made no progress");
    offset += bytesWritten;
  }
}

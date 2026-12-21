'use strict';

// QQ 音乐把 mflac / mgg 的解码逻辑放在 QQMusicCommon.dll 的 EncAndDesMediaFile 类里。
// 本脚本不实现任何解密算法，只通过 Frida 调用进程内已经初始化的解码器，
// 再把明文按块流式写到临时文件，由 Rust 端原子重命名为最终文件。

const TARGET_DLL = 'QQMusicCommon.dll';
const DEFAULT_CHUNK_SIZE = 4 * 1024 * 1024;
const MAX_CHUNK_SIZE = 16 * 1024 * 1024;

const SYMBOLS = {
  ctor: '??0EncAndDesMediaFile@@QAE@XZ',
  dtor: '??1EncAndDesMediaFile@@QAE@XZ',
  open: '?Open@EncAndDesMediaFile@@QAE_NPB_W_N1@Z',
  getSize: '?GetSize@EncAndDesMediaFile@@QAEKXZ',
  read: '?Read@EncAndDesMediaFile@@QAEKPAEK_J@Z',
};

function loadModule() {
  try {
    // Frida 17 移除了 Module.findExportByName(moduleName, symbol) 重载，
    // 这里使用 Process.getModuleByName(...).findExportByName(...)，同时兼容 Frida 16。
    return Process.getModuleByName(TARGET_DLL);
  } catch (e) {
    throw new Error('未找到模块 ' + TARGET_DLL + '，请确认 QQ 音乐正在运行: ' + e.message);
  }
}

const qqMusicModule = loadModule();

function resolveExport(symbol) {
  const address = qqMusicModule.findExportByName(symbol);
  if (address === null) {
    throw new Error(
      '未在 ' + TARGET_DLL + ' 中找到导出符号 ' + symbol + '，QQ 音乐版本可能已变化'
    );
  }
  return address;
}

// 构造函数在 C++ ABI 中没有返回值，返回类型写成 void 避免无意义的寄存器读取。
const EncAndDesMediaFileCtor = new NativeFunction(
  resolveExport(SYMBOLS.ctor),
  'void',
  ['pointer'],
  'thiscall'
);

const EncAndDesMediaFileDtor = new NativeFunction(
  resolveExport(SYMBOLS.dtor),
  'void',
  ['pointer'],
  'thiscall'
);

const EncAndDesMediaFileOpen = new NativeFunction(
  resolveExport(SYMBOLS.open),
  'bool',
  ['pointer', 'pointer', 'bool', 'bool'],
  'thiscall'
);

const EncAndDesMediaFileGetSize = new NativeFunction(
  resolveExport(SYMBOLS.getSize),
  'uint32',
  ['pointer'],
  'thiscall'
);

const EncAndDesMediaFileRead = new NativeFunction(
  resolveExport(SYMBOLS.read),
  'uint',
  ['pointer', 'pointer', 'uint', 'uint64'],
  'thiscall'
);

// 复用一个读缓冲区，避免每处理一个文件都在目标进程里申请/等待回收大块内存。
let scratchBuffer = null;
let scratchCapacity = 0;

function getScratchBuffer(size) {
  if (scratchBuffer === null || scratchCapacity < size) {
    scratchBuffer = Memory.alloc(size);
    scratchCapacity = size;
  }
  return scratchBuffer;
}

rpc.exports = {
  decrypt: function (srcFileName, tmpFileName, chunkSize) {
    if (typeof srcFileName !== 'string' || srcFileName.length === 0) {
      throw new Error('无效的源文件路径');
    }
    if (typeof tmpFileName !== 'string' || tmpFileName.length === 0) {
      throw new Error('无效的临时文件路径');
    }

    let step = DEFAULT_CHUNK_SIZE;
    if (typeof chunkSize === 'number' && chunkSize > 0) {
      step = Math.min(Math.floor(chunkSize), MAX_CHUNK_SIZE);
    }

    // EncAndDesMediaFile 实例大小 0x28 字节（沿用原项目观察值）。
    const handle = Memory.alloc(0x28);
    EncAndDesMediaFileCtor(handle);

    try {
      const widePath = Memory.allocUtf16String(srcFileName);
      if (!EncAndDesMediaFileOpen(handle, widePath, 1, 0)) {
        throw new Error('打开源文件失败: ' + srcFileName);
      }

      const size = EncAndDesMediaFileGetSize(handle);
      if (size === 0) {
        throw new Error('文件大小为 0 或无法读取大小: ' + srcFileName);
      }

      const output = new File(tmpFileName, 'wb');
      let offset = 0;
      let written = 0;
      try {
        while (offset < size) {
          const want = Math.min(step, size - offset);
          const buffer = getScratchBuffer(want);
          const got = EncAndDesMediaFileRead(handle, buffer, want, offset);
          if (got === 0) {
            throw new Error('读取中断: offset=' + offset + ', size=' + size);
          }
          if (got > want) {
            throw new Error('Read 返回值异常: ' + got + ' > ' + want);
          }
          output.write(buffer.readByteArray(got));
          offset += got;
          written += got;
        }
      } finally {
        if (typeof output.flush === 'function') {
          try { output.flush(); } catch (_) {}
        }
        if (typeof output.close === 'function') {
          try { output.close(); } catch (_) {}
        }
      }

      return { size: size, written: written };
    } finally {
      try {
        EncAndDesMediaFileDtor(handle);
      } catch (_) {
        // 析构失败不应覆盖真正的错误
      }
    }
  },
};

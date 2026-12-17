import AVFoundation
import AudioToolbox
import CoreAudio
import Foundation

/// C ABI 音频数据回调签名
/// - track: 0 = 麦克风 ([我]), 1 = 系统音频 ([对方])
/// - samples: 16kHz Float32 单声道 PCM 样本指针
/// - frameCount: 样本帧数
/// - userData: Rust 侧透传上下文指针
public typealias MoteAudioCallback = @convention(c) (
    Int32,
    UnsafePointer<Float>?,
    Int32,
    UnsafeMutableRawPointer?
) -> Void

/// 写入 C 字符串到调用方提供的缓冲区（保证 NUL 结尾且不越界）
private func writeCString(_ text: String, to buf: UnsafeMutablePointer<CChar>?, maxLen: Int32) {
    guard let buf = buf, maxLen > 0 else { return }
    let limit = Int(maxLen) - 1
    let utf8 = Array(text.utf8)
    let count = min(utf8.count, limit)
    for i in 0..<count {
        buf[i] = CChar(bitPattern: utf8[i])
    }
    buf[count] = 0
}

/// 跨线程回调生命周期门控：
/// 在 `disable()` 返回后，从数学上保证所有在途回调（包括 AVAudioEngine 私有队列与 Core Audio IOProc）
/// 均已退出且后续回调不会再解引用 Rust 侧 `userData`，彻底杜绝 Use-After-Free。
private final class AudioCallbackGate: @unchecked Sendable {
    private let lock = NSLock()
    private var enabled = true
    private let callback: MoteAudioCallback
    private let userData: UnsafeMutableRawPointer?

    init(callback: MoteAudioCallback, userData: UnsafeMutableRawPointer?) {
        self.callback = callback
        self.userData = userData
    }

    @inline(__always)
    func invoke(track: Int32, samples: UnsafePointer<Float>, frameCount: Int32) {
        lock.lock()
        let active = enabled
        if active {
            callback(track, samples, frameCount, userData)
        }
        lock.unlock()
    }

    func disable() {
        lock.lock()
        enabled = false
        lock.unlock()
    }
}

/// 2 阶 Butterworth 低通双二阶滤波器（Direct Form II Transposed，零堆分配）
/// 用于 48kHz/96kHz -> 16kHz 降采样前抑制 >7.2kHz 高频能量，消除混叠失真。
private struct BiquadLowPass {
    let enabled: Bool
    let b0: Float
    let b1: Float
    let b2: Float
    let a1: Float
    let a2: Float
    var z1: Float = 0.0
    var z2: Float = 0.0

    init(sampleRate: Double, cutoffHz: Double = 7200.0) {
        if sampleRate <= 16001.0 || cutoffHz >= sampleRate * 0.49 {
            self.enabled = false
            self.b0 = 1.0
            self.b1 = 0.0
            self.b2 = 0.0
            self.a1 = 0.0
            self.a2 = 0.0
            return
        }
        let omega = 2.0 * Double.pi * cutoffHz / sampleRate
        let sinW = sin(omega)
        let cosW = cos(omega)
        let q = 0.7071067811865476  // Butterworth 1/sqrt(2)
        let alpha = sinW / (2.0 * q)

        let a0 = 1.0 + alpha
        self.enabled = true
        self.b0 = Float(((1.0 - cosW) * 0.5) / a0)
        self.b1 = Float((1.0 - cosW) / a0)
        self.b2 = Float(((1.0 - cosW) * 0.5) / a0)
        self.a1 = Float((-2.0 * cosW) / a0)
        self.a2 = Float((1.0 - alpha) / a0)
    }

    @inline(__always)
    mutating func processInPlace(_ buf: UnsafeMutablePointer<Float>, count: Int) {
        guard enabled else { return }
        var s1 = z1
        var s2 = z2
        let cb0 = b0
        let cb1 = b1
        let cb2 = b2
        let ca1 = a1
        let ca2 = a2
        for i in 0..<count {
            let x = buf[i]
            let y = cb0 * x + s1
            s1 = cb1 * x - ca1 * y + s2
            s2 = cb2 * x - ca2 * y
            buf[i] = y
        }
        z1 = s1
        z2 = s2
    }
}

/// 实时线程安全的 16kHz 抗混叠重采样上下文（全部缓冲区在启动时预分配，IOProc 回调内零堆分配）
private final class SystemTapContext: @unchecked Sendable {
    let gate: AudioCallbackGate
    let srcRate: Double
    let isNonInterleaved: Bool
    let isFloat: Bool
    let bitsPerChannel: UInt32
    let channelsPerFrame: Int

    let monoCapacity: Int = 16384
    let outCapacity: Int = 16384
    let monoBuf: UnsafeMutablePointer<Float>
    let outBuf: UnsafeMutablePointer<Float>

    var lowPass: BiquadLowPass
    var phase: Double = 0.0
    var lastSample: Float = 0.0
    var hasLast: Bool = false

    init(
        gate: AudioCallbackGate,
        srcRate: Double,
        asbd: AudioStreamBasicDescription
    ) {
        self.gate = gate
        let effectiveRate = srcRate > 0 ? srcRate : 48000.0
        self.srcRate = effectiveRate
        self.isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        self.isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        self.bitsPerChannel = asbd.mBitsPerChannel
        self.channelsPerFrame = max(1, Int(asbd.mChannelsPerFrame))
        self.monoBuf = UnsafeMutablePointer<Float>.allocate(capacity: monoCapacity)
        self.outBuf = UnsafeMutablePointer<Float>.allocate(capacity: outCapacity)
        self.lowPass = BiquadLowPass(sampleRate: effectiveRate, cutoffHz: 7200.0)
    }

    deinit {
        monoBuf.deallocate()
        outBuf.deallocate()
    }

    /// 在 Core Audio IOProc 回调中执行：混音为单声道、抗混叠滤波并重采样到 16kHz Float32
    func processAudioBufferList(_ listPtr: UnsafePointer<AudioBufferList>) {
        let abl = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: listPtr))
        let numBuffers = abl.count
        if numBuffers <= 0 { return }

        if isFloat && bitsPerChannel == 32 {
            processFloat32(abl, numBuffers: numBuffers)
        } else if !isFloat && bitsPerChannel == 16 {
            processInt16(abl, numBuffers: numBuffers)
        } else if !isFloat && bitsPerChannel == 24 {
            processInt24(abl, numBuffers: numBuffers)
        } else if !isFloat && bitsPerChannel == 32 {
            processInt32(abl, numBuffers: numBuffers)
        }
    }

    private func processFloat32(_ abl: UnsafeMutableAudioBufferListPointer, numBuffers: Int) {
        if isNonInterleaved || numBuffers > 1 {
            let firstBuf = abl[0]
            guard firstBuf.mData != nil else { return }
            let bytesPerFrame = MemoryLayout<Float>.size * max(1, Int(firstBuf.mNumberChannels))
            let totalFrames = Int(firstBuf.mDataByteSize) / max(1, bytesPerFrame)
            if totalFrames <= 0 { return }

            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    monoBuf[i] = 0.0
                }
                var validChannels = 0
                for b in 0..<numBuffers {
                    let ab = abl[b]
                    guard let raw = ab.mData else { continue }
                    let fPtr = raw.assumingMemoryBound(to: Float.self)
                    let chCount = max(1, Int(ab.mNumberChannels))
                    let bufFrames = Int(ab.mDataByteSize) / (MemoryLayout<Float>.size * chCount)
                    let safeChunk = min(chunk, max(0, bufFrames - offset))
                    if chCount == 1 {
                        for i in 0..<safeChunk {
                            monoBuf[i] += fPtr[offset + i]
                        }
                        validChannels += 1
                    } else {
                        for i in 0..<safeChunk {
                            var sum: Float = 0.0
                            let base = (offset + i) * chCount
                            for c in 0..<chCount {
                                sum += fPtr[base + c]
                            }
                            monoBuf[i] += sum / Float(chCount)
                        }
                        validChannels += 1
                    }
                }
                if validChannels > 1 {
                    let inv = 1.0 / Float(validChannels)
                    for i in 0..<chunk {
                        monoBuf[i] *= inv
                    }
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        } else {
            let ab = abl[0]
            guard let raw = ab.mData else { return }
            let chCount = max(1, Int(ab.mNumberChannels))
            let fPtr = raw.assumingMemoryBound(to: Float.self)
            let totalFrames = Int(ab.mDataByteSize) / (MemoryLayout<Float>.size * chCount)
            if totalFrames <= 0 { return }

            let inv = 1.0 / Float(chCount)
            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                if chCount == 1 {
                    for i in 0..<chunk {
                        monoBuf[i] = fPtr[offset + i]
                    }
                } else {
                    for i in 0..<chunk {
                        var sum: Float = 0.0
                        let base = (offset + i) * chCount
                        for c in 0..<chCount {
                            sum += fPtr[base + c]
                        }
                        monoBuf[i] = sum * inv
                    }
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        }
    }

    private func processInt16(_ abl: UnsafeMutableAudioBufferListPointer, numBuffers: Int) {
        if isNonInterleaved || numBuffers > 1 {
            let firstBuf = abl[0]
            guard firstBuf.mData != nil else { return }
            let bytesPerFrame = MemoryLayout<Int16>.size * max(1, Int(firstBuf.mNumberChannels))
            let totalFrames = Int(firstBuf.mDataByteSize) / max(1, bytesPerFrame)
            if totalFrames <= 0 { return }

            let scale: Float = 1.0 / 32768.0
            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    monoBuf[i] = 0.0
                }
                var validBuffers = 0
                for b in 0..<numBuffers {
                    let ab = abl[b]
                    guard let raw = ab.mData else { continue }
                    let iPtr = raw.assumingMemoryBound(to: Int16.self)
                    let chCount = max(1, Int(ab.mNumberChannels))
                    let bufFrames = Int(ab.mDataByteSize) / (MemoryLayout<Int16>.size * chCount)
                    let safeChunk = min(chunk, max(0, bufFrames - offset))
                    let chScale = scale / Float(chCount)
                    for i in 0..<safeChunk {
                        var sum: Float = 0.0
                        let base = (offset + i) * chCount
                        for c in 0..<chCount {
                            sum += Float(iPtr[base + c])
                        }
                        monoBuf[i] += sum * chScale
                    }
                    validBuffers += 1
                }
                if validBuffers > 1 {
                    let inv = 1.0 / Float(validBuffers)
                    for i in 0..<chunk {
                        monoBuf[i] *= inv
                    }
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        } else {
            let ab = abl[0]
            guard let raw = ab.mData else { return }
            let chCount = max(1, Int(ab.mNumberChannels))
            let iPtr = raw.assumingMemoryBound(to: Int16.self)
            let totalFrames = Int(ab.mDataByteSize) / (MemoryLayout<Int16>.size * chCount)
            if totalFrames <= 0 { return }

            let scale = 1.0 / (32768.0 * Float(chCount))
            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    var sum: Float = 0.0
                    let base = (offset + i) * chCount
                    for c in 0..<chCount {
                        sum += Float(iPtr[base + c])
                    }
                    monoBuf[i] = sum * scale
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        }
    }

    @inline(__always)
    private static func readInt24LE(_ bytes: UnsafePointer<UInt8>, byteIndex: Int) -> Float {
        let b0 = Int32(bytes[byteIndex])
        let b1 = Int32(bytes[byteIndex + 1]) << 8
        let b2 = Int32(bytes[byteIndex + 2]) << 16
        // 有符号扩展 24-bit -> 32-bit
        let signed = ((b0 | b1 | b2) << 8) >> 8
        return Float(signed) * (1.0 / 8388608.0)
    }

    private func processInt24(_ abl: UnsafeMutableAudioBufferListPointer, numBuffers: Int) {
        if isNonInterleaved || numBuffers > 1 {
            let firstBuf = abl[0]
            guard firstBuf.mData != nil else { return }
            let bytesPerFrame = 3 * max(1, Int(firstBuf.mNumberChannels))
            let totalFrames = Int(firstBuf.mDataByteSize) / max(1, bytesPerFrame)
            if totalFrames <= 0 { return }

            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    monoBuf[i] = 0.0
                }
                var validBuffers = 0
                for b in 0..<numBuffers {
                    let ab = abl[b]
                    guard let raw = ab.mData else { continue }
                    let uPtr = raw.assumingMemoryBound(to: UInt8.self)
                    let chCount = max(1, Int(ab.mNumberChannels))
                    let bufFrames = Int(ab.mDataByteSize) / (3 * chCount)
                    let safeChunk = min(chunk, max(0, bufFrames - offset))
                    let invCh = 1.0 / Float(chCount)
                    for i in 0..<safeChunk {
                        var sum: Float = 0.0
                        let baseByte = (offset + i) * chCount * 3
                        for c in 0..<chCount {
                            sum += Self.readInt24LE(uPtr, byteIndex: baseByte + c * 3)
                        }
                        monoBuf[i] += sum * invCh
                    }
                    validBuffers += 1
                }
                if validBuffers > 1 {
                    let inv = 1.0 / Float(validBuffers)
                    for i in 0..<chunk {
                        monoBuf[i] *= inv
                    }
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        } else {
            let ab = abl[0]
            guard let raw = ab.mData else { return }
            let chCount = max(1, Int(ab.mNumberChannels))
            let uPtr = raw.assumingMemoryBound(to: UInt8.self)
            let totalFrames = Int(ab.mDataByteSize) / (3 * chCount)
            if totalFrames <= 0 { return }

            let invCh = 1.0 / Float(chCount)
            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    var sum: Float = 0.0
                    let baseByte = (offset + i) * chCount * 3
                    for c in 0..<chCount {
                        sum += Self.readInt24LE(uPtr, byteIndex: baseByte + c * 3)
                    }
                    monoBuf[i] = sum * invCh
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        }
    }

    private func processInt32(_ abl: UnsafeMutableAudioBufferListPointer, numBuffers: Int) {
        let norm: Float = 1.0 / 2147483648.0
        if isNonInterleaved || numBuffers > 1 {
            let firstBuf = abl[0]
            guard firstBuf.mData != nil else { return }
            let bytesPerFrame = MemoryLayout<Int32>.size * max(1, Int(firstBuf.mNumberChannels))
            let totalFrames = Int(firstBuf.mDataByteSize) / max(1, bytesPerFrame)
            if totalFrames <= 0 { return }

            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    monoBuf[i] = 0.0
                }
                var validBuffers = 0
                for b in 0..<numBuffers {
                    let ab = abl[b]
                    guard let raw = ab.mData else { continue }
                    let iPtr = raw.assumingMemoryBound(to: Int32.self)
                    let chCount = max(1, Int(ab.mNumberChannels))
                    let bufFrames = Int(ab.mDataByteSize) / (MemoryLayout<Int32>.size * chCount)
                    let safeChunk = min(chunk, max(0, bufFrames - offset))
                    let chScale = norm / Float(chCount)
                    for i in 0..<safeChunk {
                        var sum: Float = 0.0
                        let base = (offset + i) * chCount
                        for c in 0..<chCount {
                            sum += Float(iPtr[base + c])
                        }
                        monoBuf[i] += sum * chScale
                    }
                    validBuffers += 1
                }
                if validBuffers > 1 {
                    let inv = 1.0 / Float(validBuffers)
                    for i in 0..<chunk {
                        monoBuf[i] *= inv
                    }
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        } else {
            let ab = abl[0]
            guard let raw = ab.mData else { return }
            let chCount = max(1, Int(ab.mNumberChannels))
            let iPtr = raw.assumingMemoryBound(to: Int32.self)
            let totalFrames = Int(ab.mDataByteSize) / (MemoryLayout<Int32>.size * chCount)
            if totalFrames <= 0 { return }

            let scale = norm / Float(chCount)
            var offset = 0
            while offset < totalFrames {
                let chunk = min(monoCapacity, totalFrames - offset)
                for i in 0..<chunk {
                    var sum: Float = 0.0
                    let base = (offset + i) * chCount
                    for c in 0..<chCount {
                        sum += Float(iPtr[base + c])
                    }
                    monoBuf[i] = sum * scale
                }
                resampleAndEmit(frameCount: chunk)
                offset += chunk
            }
        }
    }

    private func resampleAndEmit(frameCount: Int) {
        if frameCount <= 0 { return }
        if abs(srcRate - 16000.0) < 1.0 {
            gate.invoke(track: 1, samples: monoBuf, frameCount: Int32(frameCount))
            lastSample = monoBuf[frameCount - 1]
            hasLast = true
            return
        }

        // 先做 7.2kHz Butterworth 抗混叠低通滤波，再线性重采样至 16kHz
        lowPass.processInPlace(monoBuf, count: frameCount)

        let step = srcRate / 16000.0
        var outCount = 0
        var pos = phase
        let limit = Double(frameCount)

        while pos < limit {
            let idx = Int(floor(pos))
            let frac = Float(pos - Double(idx))
            let s0: Float
            let s1: Float

            if idx < 0 {
                s0 = hasLast ? lastSample : monoBuf[0]
                s1 = monoBuf[0]
            } else if idx + 1 < frameCount {
                s0 = monoBuf[idx]
                s1 = monoBuf[idx + 1]
            } else {
                // 等待下一块音频的第一个样本再插值，避免边界跳变
                break
            }

            outBuf[outCount] = s0 + (s1 - s0) * frac
            outCount += 1
            if outCount == outCapacity {
                gate.invoke(track: 1, samples: outBuf, frameCount: Int32(outCount))
                outCount = 0
            }
            pos += step
        }

        if outCount > 0 {
            gate.invoke(track: 1, samples: outBuf, frameCount: Int32(outCount))
        }

        phase = pos - limit
        lastSample = monoBuf[frameCount - 1]
        hasLast = true
    }
}

/// 全局双轨采集控制器（同一时间仅允许一个活跃会话）
private final class MoteAudioCaptureController: @unchecked Sendable {
    static let shared = MoteAudioCaptureController()

    private let lock = NSLock()
    private var isCapturing = false
    private var callbackGate: AudioCallbackGate?

    // 麦克风侧状态
    private var audioEngine: AVAudioEngine?
    private var micConverter: AVAudioConverter?

    // 系统音频侧状态 (macOS 14.2+ Core Audio Process Tap)
    private var tapID: AudioObjectID = AudioObjectID(kAudioObjectUnknown)
    private var aggregateDeviceID: AudioObjectID = AudioObjectID(kAudioObjectUnknown)
    private var ioProcID: AudioDeviceIOProcID?
    private var systemIOQueue: DispatchQueue?
    private var systemContext: SystemTapContext?

    private init() {}

    func checkPermissions() -> (micStatus: Int32, systemSupported: Int32, osVersion: String) {
        let authStatus = AVCaptureDevice.authorizationStatus(for: .audio)
        let micCode: Int32
        switch authStatus {
        case .notDetermined: micCode = 0
        case .authorized: micCode = 1
        case .denied: micCode = 2
        case .restricted: micCode = 3
        @unknown default: micCode = 0
        }

        let ver = ProcessInfo.processInfo.operatingSystemVersion
        let versionStr = "\(ver.majorVersion).\(ver.minorVersion).\(ver.patchVersion)"
        let supported: Int32 =
            (ver.majorVersion > 14 || (ver.majorVersion == 14 && ver.minorVersion >= 2)) ? 1 : 0
        return (micCode, supported, versionStr)
    }

    func requestMicPermission() -> Int32 {
        let current = AVCaptureDevice.authorizationStatus(for: .audio)
        if current != .notDetermined {
            return checkPermissions().micStatus
        }
        let sem = DispatchSemaphore(value: 0)
        var granted = false
        AVCaptureDevice.requestAccess(for: .audio) { ok in
            granted = ok
            sem.signal()
        }
        _ = sem.wait(timeout: .now() + .seconds(30))
        return granted ? 1 : 2
    }

    /// 启动音频采集
    /// 返回值：
    /// - 0: 所有请求的轨道全部启动成功
    /// - 1: 降级成功（请求双轨，但系统音频采集失败，已自动降级为仅录麦克风；提示写入 errBuf）
    /// - <0: 启动失败（错误信息写入 errBuf）
    func startCapture(
        captureMic: Bool,
        captureSystem: Bool,
        callback: MoteAudioCallback,
        userData: UnsafeMutableRawPointer?,
        errBuf: UnsafeMutablePointer<CChar>?,
        errBufLen: Int32
    ) -> Int32 {
        if !captureMic && !captureSystem {
            writeCString("至少需要开启麦克风或系统音频中的一项", to: errBuf, maxLen: errBufLen)
            return -1
        }

        // 在持锁前完成可能需要弹出系统对话框的麦克风权限申请，避免长时间阻塞内部锁
        var precheckedMicPerm: Int32 = 1
        if captureMic {
            precheckedMicPerm = requestMicPermission()
        }

        lock.lock()
        defer { lock.unlock() }

        if isCapturing {
            stopCaptureLocked()
        }

        let gate = AudioCallbackGate(callback: callback, userData: userData)
        self.callbackGate = gate

        var micStarted = false
        var sysStarted = false
        var micError: String?
        var sysError: String?

        // 1. 启动麦克风轨
        if captureMic {
            if precheckedMicPerm != 1 {
                micError = "未获得麦克风访问权限，请在「系统设置 → 隐私与安全性 → 麦克风」中允许 Mote"
            } else {
                do {
                    try startMicLocked(gate: gate)
                    micStarted = true
                } catch {
                    micError = "麦克风启动失败: \(error.localizedDescription)"
                }
            }
        }

        // 2. 启动系统音频轨 (macOS 14.2+ Core Audio Process Tap)
        if captureSystem {
            if #available(macOS 14.2, *) {
                do {
                    try startSystemTapLocked(gate: gate)
                    sysStarted = true
                } catch {
                    sysError = "系统音频采集不可用: \(error.localizedDescription)"
                }
            } else {
                sysError = "当前 macOS 版本低于 14.2，不支持系统音频采集"
            }
        }

        // 3. 判定结果（优雅降级或清理回滚）
        if captureMic && captureSystem {
            if micStarted && sysStarted {
                isCapturing = true
                return 0
            } else if micStarted && !sysStarted {
                isCapturing = true
                let hint = sysError ?? "系统音频权限未开启，已自动降级为仅录制麦克风"
                writeCString(hint, to: errBuf, maxLen: errBufLen)
                return 1
            } else if !micStarted && sysStarted {
                stopCaptureLocked()
                writeCString(micError ?? "麦克风启动失败", to: errBuf, maxLen: errBufLen)
                return -2
            } else {
                stopCaptureLocked()
                let msg = [micError, sysError].compactMap { $0 }.joined(separator: "；")
                writeCString(msg.isEmpty ? "音频采集启动失败" : msg, to: errBuf, maxLen: errBufLen)
                return -3
            }
        } else if captureMic {
            if micStarted {
                isCapturing = true
                return 0
            } else {
                stopCaptureLocked()
                writeCString(micError ?? "麦克风启动失败", to: errBuf, maxLen: errBufLen)
                return -2
            }
        } else {
            if sysStarted {
                isCapturing = true
                return 0
            } else {
                stopCaptureLocked()
                writeCString(sysError ?? "系统音频采集启动失败", to: errBuf, maxLen: errBufLen)
                return -4
            }
        }
    }

    func stopCapture() {
        lock.lock()
        defer { lock.unlock() }
        stopCaptureLocked()
    }

    private func stopCaptureLocked() {
        isCapturing = false

        // 0. 立即关闭回调门控：disable() 返回后保证所有在途 C 回调已退出且后续不再调用，
        //    彻底杜绝 AVAudioEngine 异步 tap 回调引发 Rust 侧 Use-After-Free。
        if let gate = callbackGate {
            gate.disable()
            callbackGate = nil
        }

        // 1. 停止并释放麦克风 AVAudioEngine
        if let engine = audioEngine {
            engine.inputNode.removeTap(onBus: 0)
            engine.stop()
            audioEngine = nil
        }
        micConverter = nil

        // 2. 停止并销毁 Core Audio Process Tap 与 Aggregate Device
        if aggregateDeviceID != AudioObjectID(kAudioObjectUnknown) {
            if let procID = ioProcID {
                _ = AudioDeviceStop(aggregateDeviceID, procID)
                _ = AudioDeviceDestroyIOProcID(aggregateDeviceID, procID)
                ioProcID = nil
            }
            _ = AudioHardwareDestroyAggregateDevice(aggregateDeviceID)
            aggregateDeviceID = AudioObjectID(kAudioObjectUnknown)
        }

        if tapID != AudioObjectID(kAudioObjectUnknown) {
            if #available(macOS 14.2, *) {
                _ = AudioHardwareDestroyProcessTap(tapID)
            }
            tapID = AudioObjectID(kAudioObjectUnknown)
        }

        // 3. 排空系统音频回调队列上的在途任务，确保返回后彻底静止
        if let q = systemIOQueue {
            q.sync {}
            systemIOQueue = nil
        }

        systemContext = nil
    }

    private func startMicLocked(gate: AudioCallbackGate) throws {
        let engine = AVAudioEngine()
        let inputNode = engine.inputNode
        let inputFormat = inputNode.outputFormat(forBus: 0)

        if inputFormat.sampleRate <= 0 || inputFormat.channelCount == 0 {
            throw NSError(
                domain: "MoteAudioBridge",
                code: -101,
                userInfo: [NSLocalizedDescriptionKey: "未检测到可用的麦克风输入设备"]
            )
        }

        guard
            let targetFormat = AVAudioFormat(
                commonFormat: .pcmFormatFloat32,
                sampleRate: 16000.0,
                channels: 1,
                interleaved: false
            )
        else {
            throw NSError(
                domain: "MoteAudioBridge",
                code: -102,
                userInfo: [NSLocalizedDescriptionKey: "无法初始化 16kHz 目标音频格式"]
            )
        }

        guard let converter = AVAudioConverter(from: inputFormat, to: targetFormat) else {
            throw NSError(
                domain: "MoteAudioBridge",
                code: -103,
                userInfo: [NSLocalizedDescriptionKey: "无法创建麦克风重采样转换器"]
            )
        }

        let ratio = 16000.0 / inputFormat.sampleRate
        // 预分配输出缓冲并在 tap 回调内复用，减少高频堆分配
        var cachedOutCapacity: AVAudioFrameCount = max(2048, AVAudioFrameCount(ceil(4096.0 * ratio)) + 64)
        var cachedOutBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: cachedOutCapacity)

        inputNode.installTap(onBus: 0, bufferSize: 2048, format: inputFormat) { buffer, _ in
            let inFrames = Int(buffer.frameLength)
            if inFrames <= 0 { return }

            let estOutFrames = AVAudioFrameCount(max(64, Int(ceil(Double(inFrames) * ratio)) + 32))
            if cachedOutBuffer == nil || estOutFrames > cachedOutCapacity {
                cachedOutCapacity = estOutFrames
                cachedOutBuffer = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: cachedOutCapacity)
            }
            guard let outBuffer = cachedOutBuffer else { return }
            outBuffer.frameLength = 0

            var consumed = false
            var convErr: NSError?
            let status = converter.convert(to: outBuffer, error: &convErr) { _, outStatus in
                if consumed {
                    outStatus.pointee = .noDataNow
                    return nil
                }
                consumed = true
                outStatus.pointee = .haveData
                return buffer
            }

            if status == .error || convErr != nil {
                return
            }

            let outFrames = Int(outBuffer.frameLength)
            if outFrames > 0, let channelData = outBuffer.floatChannelData {
                gate.invoke(track: 0, samples: channelData[0], frameCount: Int32(outFrames))
            }
        }

        do {
            engine.prepare()
            try engine.start()
        } catch {
            inputNode.removeTap(onBus: 0)
            engine.stop()
            throw error
        }
        self.audioEngine = engine
        self.micConverter = converter
    }

    @available(macOS 14.2, *)
    private func startSystemTapLocked(gate: AudioCallbackGate) throws {
        // 创建全局立体声 Process Tap（不排除任何外部进程，且绝不静音系统播放）
        let tapDesc = CATapDescription(stereoGlobalTapButExcludeProcesses: [])
        tapDesc.name = "MoteSystemAudioTap"
        tapDesc.isPrivate = true
        tapDesc.muteBehavior = .unmuted

        var createdTapID = AudioObjectID(kAudioObjectUnknown)
        let tapStatus = AudioHardwareCreateProcessTap(tapDesc, &createdTapID)
        guard tapStatus == noErr, createdTapID != AudioObjectID(kAudioObjectUnknown) else {
            throw NSError(
                domain: "MoteAudioBridge",
                code: Int(tapStatus),
                userInfo: [
                    NSLocalizedDescriptionKey:
                        "创建 Core Audio Process Tap 失败 (OSStatus=\(tapStatus))，请确认系统音频录制权限已授权"
                ]
            )
        }
        self.tapID = createdTapID

        // 查询 Tap 输出流格式
        var tapASBD = AudioStreamBasicDescription()
        var asbdSize = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        var fmtAddr = AudioObjectPropertyAddress(
            mSelector: kAudioTapPropertyFormat,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        let fmtStatus = AudioObjectGetPropertyData(createdTapID, &fmtAddr, 0, nil, &asbdSize, &tapASBD)
        if fmtStatus != noErr || tapASBD.mSampleRate <= 0 {
            tapASBD.mSampleRate = 48000.0
            tapASBD.mFormatID = kAudioFormatLinearPCM
            tapASBD.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked
            tapASBD.mBitsPerChannel = 32
            tapASBD.mChannelsPerFrame = 2
        }

        // 创建私有 Aggregate Device 挂载上述 Tap
        let tapUID = tapDesc.uuid.uuidString
        let aggUID = "com.mote.notes.tap-agg.\(UUID().uuidString)"
        let subTapConfig: [String: Any] = [
            kAudioSubTapUIDKey as String: tapUID,
            kAudioSubTapDriftCompensationKey as String: true,
        ]
        let aggConfig: [String: Any] = [
            kAudioAggregateDeviceNameKey as String: "MoteSystemTapAggregate",
            kAudioAggregateDeviceUIDKey as String: aggUID,
            kAudioAggregateDeviceIsPrivateKey as String: true,
            kAudioAggregateDeviceIsStackedKey as String: false,
            kAudioAggregateDeviceTapAutoStartKey as String: true,
            kAudioAggregateDeviceTapListKey as String: [subTapConfig],
        ]

        var createdAggID = AudioObjectID(kAudioObjectUnknown)
        let aggStatus = AudioHardwareCreateAggregateDevice(aggConfig as CFDictionary, &createdAggID)
        guard aggStatus == noErr, createdAggID != AudioObjectID(kAudioObjectUnknown) else {
            _ = AudioHardwareDestroyProcessTap(createdTapID)
            self.tapID = AudioObjectID(kAudioObjectUnknown)
            throw NSError(
                domain: "MoteAudioBridge",
                code: Int(aggStatus),
                userInfo: [
                    NSLocalizedDescriptionKey: "创建私有 Aggregate Device 失败 (OSStatus=\(aggStatus))"
                ]
            )
        }
        self.aggregateDeviceID = createdAggID

        // 查询 Aggregate Device 实际标称采样率
        var nominalRate: Float64 = tapASBD.mSampleRate
        var rateSize = UInt32(MemoryLayout<Float64>.size)
        var rateAddr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyNominalSampleRate,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        if AudioObjectGetPropertyData(createdAggID, &rateAddr, 0, nil, &rateSize, &nominalRate) != noErr
            || nominalRate <= 0
        {
            nominalRate = tapASBD.mSampleRate > 0 ? tapASBD.mSampleRate : 48000.0
        }

        let ctx = SystemTapContext(
            gate: gate,
            srcRate: nominalRate,
            asbd: tapASBD
        )
        self.systemContext = ctx

        let ioQueue = DispatchQueue(label: "com.mote.notes.system-audio-tap", qos: .userInteractive)
        self.systemIOQueue = ioQueue
        var procID: AudioDeviceIOProcID?
        let procStatus = AudioDeviceCreateIOProcIDWithBlock(&procID, createdAggID, ioQueue) {
            _, inInputData, _, _, _ in
            ctx.processAudioBufferList(inInputData)
        }
        guard procStatus == noErr, let validProcID = procID else {
            _ = AudioHardwareDestroyAggregateDevice(createdAggID)
            _ = AudioHardwareDestroyProcessTap(createdTapID)
            ioQueue.sync {}
            self.systemIOQueue = nil
            self.aggregateDeviceID = AudioObjectID(kAudioObjectUnknown)
            self.tapID = AudioObjectID(kAudioObjectUnknown)
            self.systemContext = nil
            throw NSError(
                domain: "MoteAudioBridge",
                code: Int(procStatus),
                userInfo: [
                    NSLocalizedDescriptionKey: "注册系统音频 IOProc 失败 (OSStatus=\(procStatus))"
                ]
            )
        }
        self.ioProcID = validProcID

        let startStatus = AudioDeviceStart(createdAggID, validProcID)
        guard startStatus == noErr else {
            _ = AudioDeviceDestroyIOProcID(createdAggID, validProcID)
            _ = AudioHardwareDestroyAggregateDevice(createdAggID)
            _ = AudioHardwareDestroyProcessTap(createdTapID)
            ioQueue.sync {}
            self.systemIOQueue = nil
            self.ioProcID = nil
            self.aggregateDeviceID = AudioObjectID(kAudioObjectUnknown)
            self.tapID = AudioObjectID(kAudioObjectUnknown)
            self.systemContext = nil
            throw NSError(
                domain: "MoteAudioBridge",
                code: Int(startStatus),
                userInfo: [
                    NSLocalizedDescriptionKey: "启动系统音频采集设备失败 (OSStatus=\(startStatus))"
                ]
            )
        }
    }
}

// MARK: - C ABI Exports

@_cdecl("mote_audio_check_permissions")
public func mote_audio_check_permissions(
    micStatusOut: UnsafeMutablePointer<Int32>?,
    systemSupportedOut: UnsafeMutablePointer<Int32>?,
    versionBuf: UnsafeMutablePointer<CChar>?,
    versionBufLen: Int32
) {
    let info = MoteAudioCaptureController.shared.checkPermissions()
    micStatusOut?.pointee = info.micStatus
    systemSupportedOut?.pointee = info.systemSupported
    writeCString(info.osVersion, to: versionBuf, maxLen: versionBufLen)
}

@_cdecl("mote_audio_request_mic_permission")
public func mote_audio_request_mic_permission() -> Int32 {
    return MoteAudioCaptureController.shared.requestMicPermission()
}

@_cdecl("mote_audio_start_capture")
public func mote_audio_start_capture(
    captureMic: Bool,
    captureSystem: Bool,
    callback: MoteAudioCallback?,
    userData: UnsafeMutableRawPointer?,
    errBuf: UnsafeMutablePointer<CChar>?,
    errBufLen: Int32
) -> Int32 {
    guard let callback = callback else {
        writeCString("内部错误：缺少音频数据回调函数", to: errBuf, maxLen: errBufLen)
        return -10
    }
    return MoteAudioCaptureController.shared.startCapture(
        captureMic: captureMic,
        captureSystem: captureSystem,
        callback: callback,
        userData: userData,
        errBuf: errBuf,
        errBufLen: errBufLen
    )
}

@_cdecl("mote_audio_stop_capture")
public func mote_audio_stop_capture() {
    MoteAudioCaptureController.shared.stopCapture()
}

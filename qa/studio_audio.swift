import AudioToolbox
import CoreAudio
import Foundation

struct AudioCheckError: Error {
    let stage: String
    let status: OSStatus
}

func check(_ status: OSStatus, _ stage: String) throws {
    if status != noErr { throw AudioCheckError(stage: stage, status: status) }
}

func address(_ selector: AudioObjectPropertySelector,
             _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain)
}

func scalar(_ device: AudioObjectID, _ selector: AudioObjectPropertySelector) -> UInt32? {
    var property = address(selector)
    var value: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    guard AudioObjectGetPropertyData(device, &property, 0, nil, &size, &value) == noErr else { return nil }
    return value
}

func string(_ device: AudioObjectID, _ selector: AudioObjectPropertySelector) -> String {
    var property = address(selector)
    var value: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout.size(ofValue: value))
    guard AudioObjectGetPropertyData(device, &property, 0, nil, &size, &value) == noErr else { return "" }
    return (value?.takeRetainedValue() as String?) ?? ""
}

func outputStreamCount(_ device: AudioDeviceID) -> Int {
    var property = address(kAudioDevicePropertyStreams, kAudioDevicePropertyScopeOutput)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(device, &property, 0, nil, &size) == noErr else { return 0 }
    return Int(size) / MemoryLayout<AudioStreamID>.size
}

func isVirtual(_ transport: UInt32?) -> Bool {
    if transport == kAudioDeviceTransportTypeVirtual { return true }
    if #available(macOS 26.0, *) { return transport == kAudioDeviceTransportTypeRemoteScreen }
    return false
}

func matchesSharing(_ device: AudioDeviceID) -> Bool {
    let transport = scalar(device, kAudioDevicePropertyTransportType)
    guard isVirtual(transport), outputStreamCount(device) > 0,
          scalar(device, kAudioDevicePropertyDeviceIsAlive) == 1 else { return false }
    let name = string(device, kAudioObjectPropertyName).lowercased()
    let uid = string(device, kAudioDevicePropertyDeviceUID).lowercased()
    let manufacturer = string(device, kAudioObjectPropertyManufacturer).lowercased()
    let apple = ["apple", "apple inc.", "apple inc"].contains(manufacturer) || uid.hasPrefix("com.apple.")
    return apple && (name.contains("screen sharing") || name.contains("apple remote desktop") ||
                     uid.contains("screensharing") || uid.contains("appleremotedesktop"))
}

func devices() throws -> [AudioDeviceID] {
    let system = AudioObjectID(kAudioObjectSystemObject)
    var property = address(kAudioHardwarePropertyDevices)
    var size: UInt32 = 0
    try check(AudioObjectGetPropertyDataSize(system, &property, 0, nil, &size), "device list size")
    guard size > 0 else { return [] }
    var list = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
    try list.withUnsafeMutableBytes { buffer in
        try check(AudioObjectGetPropertyData(system, &property, 0, nil, &size, buffer.baseAddress!), "device list")
    }
    return Array(list.prefix(Int(size) / MemoryLayout<AudioDeviceID>.size))
}

func emit(_ values: [String: Any]) {
    let data = try! JSONSerialization.data(withJSONObject: values, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    fflush(stdout)
}

// Exactly 2.8 seconds: 0.6 s silence, 0.75 s at 997 Hz, 0.3 s silence,
// 0.75 s at 1739 Hz, and 0.4 s silence. Amplitude is 0.08 with short ramps.
final class Tone {
    let samples: [Float]
    var cursor = 0

    init(rate: Double) {
        samples = (0..<Int(rate * 2.8)).map { frame in
            let time = Double(frame) / rate
            let start = time < 1.65 ? 0.60 : 1.65
            let frequency = time < 1.65 ? 997.0 : 1739.0
            let offset = time - start
            guard offset >= 0, offset < 0.75 else { return 0 }
            let envelope = min(1, offset / 0.015, (0.75 - offset) / 0.015)
            return Float(0.08 * envelope * sin(2 * .pi * frequency * offset))
        }
    }
}

func play(on device: AudioDeviceID) throws {
    var description = AudioComponentDescription(componentType: kAudioUnitType_Output,
        componentSubType: kAudioUnitSubType_HALOutput, componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0, componentFlagsMask: 0)
    guard let component = AudioComponentFindNext(nil, &description) else {
        throw AudioCheckError(stage: "find HAL output", status: -1)
    }
    var instance: AudioComponentInstance?
    try check(AudioComponentInstanceNew(component, &instance), "create HAL output")
    guard let output = instance else { throw AudioCheckError(stage: "create HAL output", status: -1) }
    defer { AudioComponentInstanceDispose(output) }

    var enabled: UInt32 = 1
    var disabled: UInt32 = 0
    let scalarSize = UInt32(MemoryLayout<UInt32>.size)
    try check(AudioUnitSetProperty(output, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Output, 0,
                                   &enabled, scalarSize), "enable HAL output")
    try check(AudioUnitSetProperty(output, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Input, 1,
                                   &disabled, scalarSize), "disable HAL input")
    var target = device
    try check(AudioUnitSetProperty(output, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                   &target, scalarSize), "bind selected device")
    func verifyBinding() throws {
        var actual: AudioDeviceID = 0
        var size = scalarSize
        try check(AudioUnitGetProperty(output, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                       &actual, &size), "read HAL device binding")
        guard actual == device, matchesSharing(actual) else {
            throw AudioCheckError(stage: "verify sharing output binding", status: -1)
        }
    }
    try verifyBinding()

    var format = AudioStreamBasicDescription()
    var size = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
    try check(AudioUnitGetProperty(output, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0,
                                   &format, &size), "inspect bound device format")
    guard (8000...192000).contains(format.mSampleRate), (1...8).contains(format.mChannelsPerFrame) else {
        throw AudioCheckError(stage: "validate bound device format", status: -1)
    }
    let tone = Tone(rate: format.mSampleRate)
    format.mFormatID = kAudioFormatLinearPCM
    format.mFormatFlags = kAudioFormatFlagsNativeFloatPacked | kAudioFormatFlagIsNonInterleaved
    format.mBytesPerPacket = 4
    format.mFramesPerPacket = 1
    format.mBytesPerFrame = 4
    format.mBitsPerChannel = 32
    try check(AudioUnitSetProperty(output, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0,
                                   &format, size), "set HAL callback format")

    var callback = AURenderCallbackStruct(inputProc: { state, _, _, _, frames, io in
        guard let io else { return noErr }
        let tone = Unmanaged<Tone>.fromOpaque(state).takeUnretainedValue()
        let buffers = UnsafeMutableAudioBufferListPointer(io)
        let frames = Int(frames)
        let remaining = min(frames, tone.samples.count - tone.cursor)
        guard buffers.allSatisfy({ $0.mNumberChannels == 1 && Int($0.mDataByteSize) >= frames * 4 }) else {
            return kAudio_ParamError
        }
        for buffer in buffers {
            guard let pcm = buffer.mData?.assumingMemoryBound(to: Float.self) else { return kAudio_ParamError }
            for frame in 0..<remaining { pcm[frame] = tone.samples[tone.cursor + frame] }
            for frame in remaining..<frames { pcm[frame] = 0 }
        }
        tone.cursor += remaining
        return noErr
    }, inputProcRefCon: Unmanaged.passUnretained(tone).toOpaque())
    try check(AudioUnitSetProperty(output, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0,
                                   &callback, UInt32(MemoryLayout.size(ofValue: callback))), "set HAL callback")
    try check(AudioUnitInitialize(output), "initialize bound HAL output")
    defer { AudioUnitUninitialize(output) }
    try verifyBinding()
    emit(["event": "bound", "virtualScreenSharingOutputVerified": true])
    guard readLine() == "PLAY" else { return }
    try verifyBinding()
    try check(AudioOutputUnitStart(output), "start bound HAL output")
    Thread.sleep(forTimeInterval: 3.0)
    try check(AudioOutputUnitStop(output), "stop bound HAL output")
    emit(["event": "completed", "syntheticFramesRendered": tone.cursor,
          "allSyntheticFramesRendered": tone.cursor == tone.samples.count])
}

do {
    let list = try devices()
    let output = list.filter { outputStreamCount($0) > 0 }
    let virtual = output.filter { isVirtual(scalar($0, kAudioDevicePropertyTransportType)) }
    let matching = virtual.filter(matchesSharing)
    let system = AudioObjectID(kAudioObjectSystemObject)
    var console = stat()
    let consoleUserMatches = stat("/dev/console", &console) == 0 && console.st_uid == getuid()
    let defaultDevice = scalar(system, kAudioHardwarePropertyDefaultOutputDevice)
    emit(["event": "inventory", "outputDevices": output.count, "virtualOutputDevices": virtual.count,
          "matchingARDAudioDevices": matching.count, "consoleUserMatches": consoleUserMatches])
    if ProcessInfo.processInfo.environment["PERCHDESK_QA_AUDIO_BIND"] == "1", consoleUserMatches, matching.count == 1 {
        try play(on: matching[0])
        emit(["event": "defaults", "defaultOutputUnchanged": defaultDevice == scalar(system, kAudioHardwarePropertyDefaultOutputDevice)])
    }
} catch let error as AudioCheckError {
    emit(["event": "error", "stage": error.stage, "status": error.status])
    exit(1)
}

// Speaks a text with a macOS voice and writes the audio plus the exact start of every word.
//
//   swift tts_truth.swift <voice name> <text.txt> <out.caf> <out-words.json> [rate]
//
// `rate` is AVSpeechUtterance's rate, 0 to 1; the default is 0.5.
//
// AVSpeechSynthesizer reports a word marker with its offset in the generated audio, which gives
// synthetic speech an exact answer key for word start times (issue #11). Real speech is harder
// than this, so errors measured on it are a lower bound.
//
// Measured on macOS 27: the offset is in bytes (4 per frame here), counted from the start of a
// synthesis chunk, and a long text starts new chunks at some sentence starts. So speak one
// sentence per call (make_clips.py does) and the offset is from the start of this file.
import AVFoundation
import Foundation

let args = CommandLine.arguments
guard args.count == 5 || args.count == 6 else {
    FileHandle.standardError.write("usage: swift tts_truth.swift <voice> <text.txt> <out.caf> <out.json> [rate]\n".data(using: .utf8)!)
    exit(2)
}
let text = try String(contentsOfFile: args[2], encoding: .utf8)
guard let voice = AVSpeechSynthesisVoice.speechVoices().first(where: { $0.name == args[1] }) else {
    FileHandle.standardError.write("no voice named \(args[1])\n".data(using: .utf8)!)
    exit(2)
}
let utterance = AVSpeechUtterance(string: text)
utterance.voice = voice
if args.count == 6, let rate = Float(args[5]) { utterance.rate = rate }

final class Done: NSObject, AVSpeechSynthesizerDelegate {
    var finished = false
    func speechSynthesizer(_ s: AVSpeechSynthesizer, didFinish u: AVSpeechUtterance) { finished = true }
}

let synth = AVSpeechSynthesizer()
let done = Done()
synth.delegate = done
let out = URL(fileURLWithPath: args[3])
var file: AVAudioFile?
var sampleRate = 0.0
var bytesPerFrame: UInt32 = 0
var framesWritten: AVAudioFramePosition = 0
var bufferLengths: [AVAudioFrameCount] = []
var words: [[String: Any]] = []
var lastCallback = Date()
let ns = text as NSString

synth.write(utterance, toBufferCallback: { buffer in
    lastCallback = Date()
    // An empty buffer can arrive mid-utterance (at a comma), so it does not mean the end.
    guard let pcm = buffer as? AVAudioPCMBuffer, pcm.frameLength > 0 else { return }
    if file == nil {
        sampleRate = pcm.format.sampleRate
        bytesPerFrame = pcm.format.streamDescription.pointee.mBytesPerFrame
        file = try! AVAudioFile(forWriting: out, settings: pcm.format.settings,
                                commonFormat: pcm.format.commonFormat, interleaved: pcm.format.isInterleaved)
    }
    try! file!.write(from: pcm)
    bufferLengths.append(pcm.frameLength)
    framesWritten += AVAudioFramePosition(pcm.frameLength)
}, toMarkerCallback: { markers in
    lastCallback = Date()
    for m in markers where m.mark == .word {
        words.append([
            "word": ns.substring(with: m.textRange),
            "offset": m.byteSampleOffset,
            "location": m.textRange.location,
            "length": m.textRange.length,
            // Kept to show how the offset relates to the audio written so far.
            "frames_before": framesWritten,
            "buffers_before": bufferLengths.count,
        ])
    }
})

// The end is the delegate's didFinish; a long silence from the synthesizer is the fallback.
while !done.finished && Date().timeIntervalSince(lastCallback) < 5 {
    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
}
let result: [String: Any] = ["sample_rate": sampleRate, "frames": framesWritten, "voice": args[1], "bytes_per_frame": bytesPerFrame,
                             "buffer_lengths": bufferLengths,
                             "rate": utterance.rate, "words": words]
let data = try JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted])
try data.write(to: URL(fileURLWithPath: args[4]))
print("\(words.count) words, \(framesWritten) frames at \(sampleRate) Hz")

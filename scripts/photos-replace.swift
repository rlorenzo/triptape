// Save upscaled JPEGs into Apple Photos as edits of the existing assets.
//
//   triptape-photos-replace check LIST.tsv
//   triptape-photos-replace apply LIST.tsv [--allow-edited]
//
// LIST.tsv has one line per photo: Photos UUID <TAB> upright JPEG <TAB> model.
// Built and run by `scripts/upscale-photos.py photos-replace`; see
// .claude/skills/photo-upscale/SKILL.md.
//
// `check` only reads: it asks for Photos access and prints one JSON line per
// photo (found, size, already edited, Live Photo, library file name, date).
// `apply` saves each JPEG as an edit (PHContentEditingOutput) in ONE
// performChanges call. The asset keeps its date, location, people, albums,
// caption, favourite and file name, and Photos keeps the original, so Edit >
// Revert to Original undoes it.
//
// The JPEG must be upright with EXIF Orientation 1: Photos shows the rendered
// file as is. An asset that already has an edit is skipped unless
// --allow-edited, since the new edit replaces the old adjustments.
//
// requestContentEditingInput calls back on the main queue, so the work runs
// on a background queue while the main thread sits in dispatchMain().
import Foundation
import Photos

let formatIdentifier = "com.triptape.upscale"

func emit(_ obj: [String: Any]) {
    if let d = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]),
        let s = String(data: d, encoding: .utf8)
    {
        print(s)
        fflush(stdout)
    }
}

func fail(_ msg: String, code: Int32 = 2) -> Never {
    emit(["error": msg])
    exit(code)
}

struct Line {
    let uuid: String
    let jpeg: String
    let model: String
}

func readList(_ path: String) -> [Line] {
    guard let text = try? String(contentsOfFile: path, encoding: .utf8) else {
        fail("cannot read \(path)")
    }
    var out: [Line] = []
    for raw in text.split(separator: "\n") {
        let f = raw.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
        guard f.count == 3, !f[0].isEmpty, !f[1].isEmpty else { fail("bad line: \(raw)") }
        out.append(Line(uuid: f[0], jpeg: f[1], model: f[2]))
    }
    return out
}

func asset(_ uuid: String) -> PHAsset? {
    PHAsset.fetchAssets(withLocalIdentifiers: [uuid + "/L0/001"], options: nil).firstObject
}

let iso = ISO8601DateFormatter()

// originalFilename is deprecated in the macOS 27 SDK (renamed `filename`) but
// is the only name older SDKs have; swiftc's warning is expected.
func libraryFilename(_ a: PHAsset) -> String {
    PHAssetResource.assetResources(for: a).first?.originalFilename ?? ""
}

func describe(_ line: Line, _ a: PHAsset?) -> [String: Any] {
    var d: [String: Any] = ["uuid": line.uuid, "found": a != nil]
    guard let a = a else { return d }
    d["width"] = a.pixelWidth
    d["height"] = a.pixelHeight
    d["edited"] = a.hasAdjustments
    d["image"] = a.mediaType == .image
    d["live"] = a.mediaSubtypes.contains(.photoLive)
    d["filename"] = libraryFilename(a)
    d["taken"] = a.creationDate.map { iso.string(from: $0) } ?? ""
    d["jpeg_readable"] = FileManager.default.isReadableFile(atPath: line.jpeg)
    return d
}

func authorize() {
    var status = PHPhotoLibrary.authorizationStatus(for: .readWrite)
    if status == .notDetermined {
        let sem = DispatchSemaphore(value: 0)
        PHPhotoLibrary.requestAuthorization(for: .readWrite) { s in
            status = s
            sem.signal()
        }
        sem.wait()
    }
    guard status == .authorized else {
        fail(
            "no Photos access (status \(status.rawValue)). Allow this terminal app in "
                + "System Settings > Privacy & Security > Photos, with full access.")
    }
}

func editingOutput(_ a: PHAsset, _ line: Line) -> PHContentEditingOutput? {
    let opts = PHContentEditingInputRequestOptions()
    opts.isNetworkAccessAllowed = true
    opts.canHandleAdjustmentData = { _ in false }
    let sem = DispatchSemaphore(value: 0)
    var input: PHContentEditingInput?
    a.requestContentEditingInput(with: opts) { i, _ in
        input = i
        sem.signal()
    }
    sem.wait()
    guard let inp = input else { return nil }
    let out = PHContentEditingOutput(contentEditingInput: inp)
    do {
        let data = try Data(contentsOf: URL(fileURLWithPath: line.jpeg))
        try data.write(to: out.renderedContentURL)
    } catch {
        return nil
    }
    let info: [String: String] = ["tool": "upscayl", "model": line.model, "by": "triptape"]
    let blob = (try? JSONSerialization.data(withJSONObject: info, options: [.sortedKeys])) ?? Data()
    out.adjustmentData = PHAdjustmentData(
        formatIdentifier: formatIdentifier, formatVersion: "1", data: blob)
    return out
}

func run() {
    let args = CommandLine.arguments
    guard args.count >= 3, ["check", "apply"].contains(args[1]) else {
        fail("usage: triptape-photos-replace check|apply LIST.tsv [--allow-edited]")
    }
    let mode = args[1]
    let allowEdited = args.contains("--allow-edited")
    let lines = readList(args[2])
    authorize()
    if mode == "check" {
        for l in lines { emit(describe(l, asset(l.uuid))) }
        exit(0)
    }
    var outputs: [(Line, PHAsset, PHContentEditingOutput)] = []
    for l in lines {
        guard let a = asset(l.uuid) else {
            emit(["uuid": l.uuid, "status": "missing"])
            continue
        }
        // A still JPEG edit must never land on a video or Live Photo.
        if a.mediaType != .image || a.mediaSubtypes.contains(.photoLive) {
            emit(["uuid": l.uuid, "status": "skipped-nonstill"])
            continue
        }
        if a.hasAdjustments && !allowEdited {
            emit(["uuid": l.uuid, "status": "skipped-edited"])
            continue
        }
        guard let out = editingOutput(a, l) else {
            emit(["uuid": l.uuid, "status": "no-input"])
            continue
        }
        outputs.append((l, a, out))
    }
    if outputs.isEmpty { fail("nothing to change", code: 1) }
    let sem = DispatchSemaphore(value: 0)
    var ok = false
    var err = ""
    PHPhotoLibrary.shared().performChanges({
        for (_, a, out) in outputs {
            PHAssetChangeRequest(for: a).contentEditingOutput = out
        }
    }) { success, e in
        ok = success
        err = e.map { String(describing: $0) } ?? ""
        sem.signal()
    }
    sem.wait()
    for (l, _, _) in outputs {
        var d: [String: Any] = ["uuid": l.uuid, "status": ok ? "replaced" : "failed"]
        if let now = asset(l.uuid) {
            d["width"] = now.pixelWidth
            d["height"] = now.pixelHeight
        }
        emit(d)
    }
    emit(["changes": ok, "error": err])
    exit(ok ? 0 : 1)
}

DispatchQueue.global(qos: .userInitiated).async { run() }
dispatchMain()

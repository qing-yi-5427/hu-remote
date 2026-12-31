// Exercise Microsoft's built-in AAC MFT, with both supported raw access unit
// conventions. No render endpoint is ever created. All test inputs are silent.
#define NOMINMAX
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <wmcodecdsp.h>
#include <wrl/client.h>
#include <algorithm>
#include <cstdio>
#include <cstring>
#include <vector>

using Microsoft::WRL::ComPtr;

#define TRY(expr) do { HRESULT hr = (expr); if (FAILED(hr)) { \
    std::printf("  %s = 0x%08lX\n", #expr, hr); return hr; } } while(0)

HRESULT make_sample(ComPtr<IMFSample>& sample, DWORD size, const BYTE* data = nullptr) {
    ComPtr<IMFMediaBuffer> buffer;
    TRY(MFCreateSample(&sample));
    TRY(MFCreateMemoryBuffer(size, &buffer));
    TRY(sample->AddBuffer(buffer.Get()));
    if (data) {
        BYTE* p = nullptr;
        TRY(buffer->Lock(&p, nullptr, nullptr));
        std::memcpy(p, data, size);
        TRY(buffer->Unlock());
        TRY(buffer->SetCurrentLength(size));
    }
    return S_OK;
}

HRESULT probe(bool eld, bool raw) {
    // LC control generated using ffmpeg -f lavfi -i anullsrc=r=48000:cl=stereo
    // -frames:a 3 -c:a aac -f adts (second payload, 7-byte header stripped).
    static const BYTE lc_silence[] = {0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c};
    // android/tests/hp_fixture.py SILENCE
    static const BYTE eld_silence[] = {0, 0x68, 0x34, 0};
    const BYTE* data = eld ? eld_silence : lc_silence;
    const DWORD size = eld ? sizeof(eld_silence) : sizeof(lc_silence);
    const DWORD frames = eld ? 480 : 1024;
    std::printf("%s %s\n", eld ? "AAC-ELD" : "AAC-LC", raw ? "RAW_AAC1" : "MFAudioFormat_AAC");
    ComPtr<IMFTransform> mft;
    TRY(CoCreateInstance(CLSID_CMSAACDecMFT, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&mft)));
    ComPtr<IMFMediaType> input;
    TRY(MFCreateMediaType(&input));
    TRY(input->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio));
    TRY(input->SetGUID(MF_MT_SUBTYPE, raw ? MEDIASUBTYPE_RAW_AAC1 : MFAudioFormat_AAC));
    TRY(input->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, 2));
    TRY(input->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000));
    TRY(input->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16));
    TRY(input->SetUINT32(MF_MT_AAC_PAYLOAD_TYPE, 0));
    std::vector<BYTE> config;
    if (!raw) {
        config.resize(12);  // HEAACWAVEINFO after WAVEFORMATEX, raw payload.
        config[2] = 0xfe;   // unspecified audio profile
    }
    if (eld) config.insert(config.end(), {0xf8, 0xe6, 0x50, 0});
    else config.insert(config.end(), {0x11, 0x90});
    TRY(input->SetBlob(MF_MT_USER_DATA, config.data(), static_cast<UINT32>(config.size())));
    TRY(mft->SetInputType(0, input.Get(), 0));
    ComPtr<IMFMediaType> output;
    TRY(mft->GetOutputAvailableType(0, 0, &output));
    TRY(mft->SetOutputType(0, output.Get(), 0));
    MFT_OUTPUT_STREAM_INFO info{};
    TRY(mft->GetOutputStreamInfo(0, &info));
    UINT32 channels = 0, bits = 0, rate = 0;
    TRY(output->GetUINT32(MF_MT_AUDIO_NUM_CHANNELS, &channels));
    TRY(output->GetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, &bits));
    TRY(output->GetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, &rate));
    if (channels != 2 || rate != 48000 || bits == 0) return MF_E_INVALIDMEDIATYPE;
    TRY(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0));
    TRY(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0));
    for (int i = 0; i < 6; ++i) {
        ComPtr<IMFSample> au;
        TRY(make_sample(au, size, data));
        const auto duration = 10'000'000LL * frames / rate;
        TRY(au->SetSampleTime(duration * i));
        TRY(au->SetSampleDuration(duration));
        TRY(mft->ProcessInput(0, au.Get(), 0));
        ComPtr<IMFSample> pcm;
        TRY(make_sample(pcm, std::max<DWORD>(65536, info.cbSize)));
        MFT_OUTPUT_DATA_BUFFER buffer{};
        buffer.pSample = pcm.Get();
        DWORD flags = 0;
        HRESULT result = mft->ProcessOutput(0, 1, &buffer, &flags);
        if (buffer.pEvents) buffer.pEvents->Release();
        if (result == MF_E_TRANSFORM_NEED_MORE_INPUT) continue;
        TRY(result);
        DWORD length = 0;
        TRY(pcm->GetTotalLength(&length));
        std::printf("  PCM %u Hz, %u ch, %u bits, %lu bytes, %lu frames\n",
                    rate, channels, bits, length, length * 8 / channels / bits);
        return length == frames * channels * bits / 8 ? S_OK : E_UNEXPECTED;
    }
    std::puts("  No valid PCM returned");
    return E_FAIL;
}

int main() {
    TRY(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    TRY(MFStartup(MF_VERSION));
    bool control = false, supported = false;
    for (bool raw : {false, true}) {
        control |= SUCCEEDED(probe(false, raw));
        supported |= SUCCEEDED(probe(true, raw));
    }
    MFShutdown();
    CoUninitialize();
    std::printf("AAC-LC control=%s AAC-ELD=%s\n",
                control ? "pass" : "FAIL", supported ? "supported" : "unavailable");
    return control ? 0 : 1;
}

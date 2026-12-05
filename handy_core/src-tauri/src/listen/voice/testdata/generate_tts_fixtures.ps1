# Generate TTS speaker-discrimination fixtures (task 3.7 / gate G0) with the
# Windows SAPI voices installed by default on Windows 10/11. Self-generated
# audio carries no licensing constraints, and regenerating the files with this
# script is fully reproducible offline.
#
# Speakers: David (male, en-US), Zira (female, en-US), Huihui (female, zh-CN).
# Same voice reading two different sentences = same-speaker pairs; different
# voices = cross-speaker pairs. The Rust test in ../embedding.rs reads these
# WAV files and asserts the embeddings separate the two groups.
#
# Usage: powershell -File generate_tts_fixtures.ps1
# Output: tts_<voice>_<a|b>.wav (16 kHz, 16-bit, mono) next to this script.

Add-Type -AssemblyName System.Speech

$synth = New-Object System.Speech.Synthesis.SpeechSynthesizer
$format = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(
    16000,
    [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,
    [System.Speech.AudioFormat.AudioChannel]::Mono)

# Two sentences per voice; different content so the same-speaker pairs are not
# trivially identical waveforms.
# Keys are the SAPI voice names' middle token, matching "Microsoft <key> Desktop" exactly.
$utterances = [ordered]@{
    David  = @(
        'The quarterly review will cover budget variance across all three regional offices.',
        'Please remember to submit your travel reimbursement forms before the end of the month.')
    Zira   = @(
        'Our team finished the migration last week and the new cluster is running smoothly.',
        'Let me walk you through the updated deployment pipeline step by step.')
    Huihui = @(
        '今天的会议主要讨论产品上线的时间表和各部门的准备情况。',
        '下周一之前请大家把各自模块的测试报告发到共享文件夹里。')
}

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
foreach ($voice in $utterances.Keys) {
    $synth.SelectVoice("Microsoft $voice Desktop")
    for ($i = 0; $i -lt $utterances[$voice].Count; $i++) {
        $letter = [char](97 + $i)  # 'a', 'b', ...
        $out = Join-Path $here ("tts_{0}_{1}.wav" -f $voice, $letter)
        $synth.SetOutputToWaveFile($out, $format)
        $synth.Speak($utterances[$voice][$i])
        $synth.SetOutputToNull()
        Write-Host "wrote $out"
    }
}

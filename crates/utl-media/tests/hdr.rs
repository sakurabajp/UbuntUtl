//! HDR(PQ / HLG・BT.2020)の素材が、SDR に変換されて適切な明るさになること。
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// 10bit の灰色(輝度の符号値 Y)の 1 秒の動画を、伝達特性 `trc` で作る
fn clip(name: &str, y: u32, trc: &str, primaries: &str) -> Option<PathBuf> {
    let path = tmp(name);
    let vf = format!("color=c=gray:s=64x64:d=1:r=30,format=yuv420p10le,geq=lum={y}:cb=512:cr=512,setparams=color_trc={trc}:color_primaries={primaries}:colorspace=bt2020nc:range=tv");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", &vf, "-c:v", "libx264", "-qp", "0"])
        .arg(&path)
        .status()
        .ok()?
        .success();
    ok.then_some(path)
}

fn center(path: &std::path::Path) -> [u8; 4] {
    let mut v = utl_media::default_backend().open_video(path).unwrap();
    let f = v.frame_at(0.1).unwrap();
    let i = ((f.width * (f.height / 2) + f.width / 2) * 4) as usize;
    [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
}

#[test]
fn hdr_is_tone_mapped() {
    // 符号値 572/1023(リミテッド)≈ 0.58 = PQ の基準の白(203nit)付近。
    // 変換しなければ 150 前後の暗い灰色になるが、基準の白として明るく表示されること
    let Some(pq) = clip("hdr_pq.mp4", 572, "smpte2084", "bt2020") else {
        eprintln!("ffmpeg コマンドが無いためスキップ");
        return;
    };
    let [r, g, b, a] = center(&pq);
    assert!(r > 225 && r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2 && a == 255, "PQ: {r} {g} {b}");

    // HLG の 75%(符号値 721 ≈ 0.75)も基準の白
    let hlg = clip("hdr_hlg.mp4", 721, "arib-std-b67", "bt2020").unwrap();
    let [r, ..] = center(&hlg);
    assert!(r > 215, "HLG: {r}");

    // 同じ符号値の SDR(BT.709)は、普通の灰色のまま
    let sdr = clip("sdr_10bit.mp4", 572, "bt709", "bt709").unwrap();
    let [r, ..] = center(&sdr);
    assert!((140..170).contains(&r), "SDR: {r}");

    // プロキシも HDR の情報を引き継ぎ、同じように変換される
    let proxy = tmp("hdr_pq_proxy.mp4");
    utl_media::proxy::create_proxy(&pq, &proxy, 540, &mut |_| true).unwrap();
    let [pr, ..] = center(&proxy);
    assert!(pr.abs_diff(center(&pq)[0]) <= 8, "プロキシ: {pr}");
}

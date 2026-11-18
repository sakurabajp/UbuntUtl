//! 3D の座標変換(オブジェクトの配置・グループ制御・カメラ)。
//!
//! 座標系は AviUtl と同じく、画面中央が原点で X は右、Y は下、Z は奥が正。
//! 既定のカメラは (0, 0, -1024) から原点を見ており、Z = 0 の面がちょうど等倍に写る
//! (カメラ制御が無くても Z を変えると遠近で大きさが変わる)。

/// 4x4 行列(行優先。列ベクトルに左から掛ける)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4(pub [[f64; 4]; 4]);

/// 既定のカメラの距離(= 焦点距離)
pub const DEFAULT_CAMERA_Z: f64 = -1024.0;

impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4([[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);

    pub fn translate(x: f64, y: f64, z: f64) -> Mat4 {
        let mut m = Self::IDENTITY;
        m.0[0][3] = x;
        m.0[1][3] = y;
        m.0[2][3] = z;
        m
    }

    pub fn scale(x: f64, y: f64, z: f64) -> Mat4 {
        let mut m = Self::IDENTITY;
        m.0[0][0] = x;
        m.0[1][1] = y;
        m.0[2][2] = z;
        m
    }

    /// X 軸回転(度)。Y 下向きの座標系で、正の角度は上端が奥へ倒れる向き
    pub fn rot_x(deg: f64) -> Mat4 {
        let (s, c) = deg.to_radians().sin_cos();
        Mat4([[1.0, 0.0, 0.0, 0.0], [0.0, c, -s, 0.0], [0.0, s, c, 0.0], [0.0, 0.0, 0.0, 1.0]])
    }

    /// Y 軸回転(度)
    pub fn rot_y(deg: f64) -> Mat4 {
        let (s, c) = deg.to_radians().sin_cos();
        Mat4([[c, 0.0, s, 0.0], [0.0, 1.0, 0.0, 0.0], [-s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]])
    }

    /// Z 軸回転(度)。画面上で時計回りが正(AviUtl の「回転」と同じ)
    pub fn rot_z(deg: f64) -> Mat4 {
        let (s, c) = deg.to_radians().sin_cos();
        Mat4([[c, -s, 0.0, 0.0], [s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]])
    }

    /// X → Y → Z の順に回転する行列
    pub fn rotate(rx: f64, ry: f64, rz: f64) -> Mat4 {
        Self::rot_z(rz) * Self::rot_y(ry) * Self::rot_x(rx)
    }

    pub fn apply(&self, p: [f64; 4]) -> [f64; 4] {
        let m = &self.0;
        std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3] * p[3])
    }

    /// 点(w = 1)を変換する
    pub fn point(&self, p: [f64; 3]) -> [f64; 3] {
        let v = self.apply([p[0], p[1], p[2], 1.0]);
        [v[0], v[1], v[2]]
    }

    /// GPU(WGSL の mat4x4、列優先)用
    pub fn to_gpu(&self) -> [[f32; 4]; 4] {
        std::array::from_fn(|c| std::array::from_fn(|r| self.0[r][c] as f32))
    }
}

impl std::ops::Mul for Mat4 {
    type Output = Mat4;
    fn mul(self, o: Mat4) -> Mat4 {
        Mat4(std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| self.0[r][k] * o.0[k][c]).sum())))
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(a: [f64; 3]) -> Option<[f64; 3]> {
    let l = dot(a, a).sqrt();
    (l > 1e-9).then(|| [a[0] / l, a[1] / l, a[2] / l])
}

/// カメラ(視点・注視点・傾き・焦点距離)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub eye: [f64; 3],
    pub target: [f64; 3],
    /// 傾き(度。視線を軸にした回転)
    pub roll: f64,
    /// 焦点距離(画面上のピクセル)。既定は 1024 で、視点から 1024 離れた面が等倍に写る
    pub focal: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self { eye: [0.0, 0.0, DEFAULT_CAMERA_Z], target: [0.0; 3], roll: 0.0, focal: -DEFAULT_CAMERA_Z }
    }
}

impl Camera {
    /// 視野角(度)から焦点距離を決める。0 以下なら既定(1024)
    pub fn focal_for_fov(fov_deg: f64, height: f64) -> f64 {
        if fov_deg <= 0.0 || fov_deg >= 179.0 {
            -DEFAULT_CAMERA_Z
        } else {
            height / 2.0 / (fov_deg.to_radians() / 2.0).tan()
        }
    }

    /// ワールド座標 → カメラ座標(X 右・Y 下・Z 視線方向)
    pub fn view(&self) -> Mat4 {
        let f = normalize(sub(self.target, self.eye)).unwrap_or([0.0, 0.0, 1.0]);
        // 画面の下向きの目安は +Y。真上・真下を向いているときは +Z を使う
        let r = normalize(cross([0.0, 1.0, 0.0], f)).or_else(|| normalize(cross([0.0, 0.0, 1.0], f))).unwrap_or([1.0, 0.0, 0.0]);
        let d = cross(f, r);
        let (s, c) = self.roll.to_radians().sin_cos();
        let (r, d) = ([r[0] * c + d[0] * s, r[1] * c + d[1] * s, r[2] * c + d[2] * s], [d[0] * c - r[0] * s, d[1] * c - r[1] * s, d[2] * c - r[2] * s]);
        let e = self.eye;
        Mat4([
            [r[0], r[1], r[2], -dot(r, e)],
            [d[0], d[1], d[2], -dot(d, e)],
            [f[0], f[1], f[2], -dot(f, e)],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    /// ワールド座標 → クリップ座標(画面 `w`x`h`)。視点より後ろは GPU の z 範囲外になり描かれない
    pub fn clip(&self, w: f64, h: f64) -> Mat4 {
        let f = self.focal;
        let proj = Mat4([
            [2.0 * f / w.max(1.0), 0.0, 0.0, 0.0],
            [0.0, -2.0 * f / h.max(1.0), 0.0, 0.0],
            // z_clip = w_clip / 2(視点の前なら 0 ≤ z ≤ w に収まる)
            [0.0, 0.0, 0.5, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ]);
        proj * self.view()
    }
}

/// クリップ座標 → 画面座標(左上原点・ピクセル)。視点の後ろなら None
pub fn clip_to_screen(c: [f64; 4], w: f64, h: f64) -> Option<[f64; 2]> {
    (c[3] > 1e-6).then(|| [(c[0] / c[3] + 1.0) / 2.0 * w, (1.0 - c[1] / c[3]) / 2.0 * h])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(m: &Mat4, p: [f64; 3], w: f64, h: f64) -> [f64; 2] {
        clip_to_screen(m.apply([p[0], p[1], p[2], 1.0]), w, h).unwrap()
    }

    fn close(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6
    }

    #[test]
    fn default_camera_is_identity_on_z0() {
        let m = Camera::default().clip(1920.0, 1080.0);
        assert!(close(screen(&m, [0.0, 0.0, 0.0], 1920.0, 1080.0), [960.0, 540.0]));
        assert!(close(screen(&m, [100.0, -50.0, 0.0], 1920.0, 1080.0), [1060.0, 490.0]));
        // 奥(Z = 1024)は半分の大きさ
        assert!(close(screen(&m, [100.0, 0.0, 1024.0], 1920.0, 1080.0), [1010.0, 540.0]));
        // 視点の後ろは写らない
        assert!(clip_to_screen(m.apply([0.0, 0.0, -2000.0, 1.0]), 1920.0, 1080.0).is_none());
    }

    #[test]
    fn rotations() {
        // 時計回り 90 度: 右 → 下
        let p = Mat4::rot_z(90.0).point([1.0, 0.0, 0.0]);
        assert!((p[0]).abs() < 1e-9 && (p[1] - 1.0).abs() < 1e-9);
        // Y 軸 90 度: 右 → 手前(-Z)… 右手系の向き
        let p = Mat4::rot_y(90.0).point([1.0, 0.0, 0.0]);
        assert!((p[2] + 1.0).abs() < 1e-9);
        let m = Mat4::translate(1.0, 2.0, 3.0) * Mat4::scale(2.0, 2.0, 2.0);
        assert_eq!(m.point([1.0, 1.0, 1.0]), [3.0, 4.0, 5.0]);
        // GPU 用は列優先
        assert_eq!(Mat4::translate(5.0, 6.0, 7.0).to_gpu()[3], [5.0, 6.0, 7.0, 1.0]);
    }

    #[test]
    fn camera_moves() {
        let (w, h) = (640.0, 480.0);
        // 右へ動いたカメラ(注視点も右)では、原点が左に写る
        let cam = Camera { eye: [100.0, 0.0, -1024.0], target: [100.0, 0.0, 0.0], ..Default::default() };
        assert!(close(screen(&cam.clip(w, h), [0.0, 0.0, 0.0], w, h), [220.0, 240.0]));
        // 傾き 90 度: 右にあるものが上(または下)に写る
        let cam = Camera { roll: 90.0, ..Default::default() };
        let s = screen(&cam.clip(w, h), [100.0, 0.0, 0.0], w, h);
        assert!((s[0] - 320.0).abs() < 1e-6 && (s[1] - 240.0).abs() > 99.0);
        // 視野角
        assert!((Camera::focal_for_fov(90.0, 480.0) - 240.0).abs() < 1e-9);
        assert_eq!(Camera::focal_for_fov(0.0, 480.0), 1024.0);
        // 真上から見下ろしても破綻しない
        let cam = Camera { eye: [0.0, -1000.0, 0.0], target: [0.0; 3], ..Default::default() };
        assert!(cam.clip(w, h).0.iter().flatten().all(|v| v.is_finite()));
    }
}

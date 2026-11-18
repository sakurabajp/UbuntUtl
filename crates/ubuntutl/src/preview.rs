//! プレビュー。utl-render のコンポジタが GPU で合成した画像を表示する。

use crate::app::UtlApp;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use eframe::egui_wgpu;
use utl_render::{wgpu, Compositor};

pub struct GpuPreview {
    render_state: egui_wgpu::RenderState,
    compositor: Compositor,
    /// egui に登録したテクスチャと、その時点の出力テクスチャの世代
    texture: Option<(egui::TextureId, u64)>,
}

impl GpuPreview {
    pub fn new(render_state: &egui_wgpu::RenderState) -> Self {
        let compositor = Compositor::new(render_state.device.clone(), render_state.queue.clone());
        Self { render_state: render_state.clone(), compositor, texture: None }
    }

    /// 動画出力など、別スレッドで GPU を使うためのデバイス
    pub fn device_queue(&self) -> (wgpu::Device, wgpu::Queue) {
        (self.render_state.device.clone(), self.render_state.queue.clone())
    }

    /// 出力テクスチャを egui に登録する(サイズ変更で作り直されたら差し替える)
    fn texture_id(&mut self) -> egui::TextureId {
        let generation = self.compositor.output_generation();
        let view = self.compositor.output_view();
        let device = &self.render_state.device;
        let mut renderer = self.render_state.renderer.write();
        match self.texture {
            Some((id, g)) if g == generation => id,
            Some((id, _)) => {
                renderer.update_egui_texture_from_wgpu_texture(device, view, wgpu::FilterMode::Linear, id);
                self.texture = Some((id, generation));
                id
            }
            None => {
                let id = renderer.register_native_texture(device, view, wgpu::FilterMode::Linear);
                self.texture = Some((id, generation));
                id
            }
        }
    }
}

pub fn show(app: &mut UtlApp, ui: &mut egui::Ui) {
    let avail = ui.available_rect_before_wrap();
    ui.allocate_rect(avail, Sense::hover());
    let s = &app.project.settings;
    let (w, h) = (s.width.max(1) as f32, s.height.max(1) as f32);
    let k = ((avail.width() - 16.0) / w).min((avail.height() - 16.0) / h).max(0.01);
    let screen = Rect::from_center_size(avail.center(), Vec2::new(w * k, h * k));
    let painter = ui.painter_at(avail);
    let playing = app.is_playing();

    let Some(gpu) = app.gpu.as_mut() else {
        painter.rect_filled(screen, 0.0, Color32::BLACK);
        painter.text(screen.center(), Align2::CENTER_CENTER, "GPU を初期化できなかったためプレビューできません", FontId::proportional(16.0), Color32::LIGHT_RED);
        return;
    };

    // 再生中は次の 0.5 秒ほどの動画フレームを先読みさせる
    gpu.compositor.prefetch_frames = if playing { 15 } else { 0 };
    let report = gpu.compositor.render(&app.project, app.frame, &app.media);
    let tex = gpu.texture_id();
    painter.image(tex, screen, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);

    // 選択オブジェクトの枠
    if let Some(sel) = app.selected
        && let Some((_, corners)) = report.bounds.iter().find(|(id, _)| *id == sel)
    {
        let pts: Vec<Pos2> = corners.iter().map(|c| screen.min + Vec2::new(c[0], c[1]) * k).collect();
        painter.add(Shape::closed_line(pts, Stroke::new(1.5, Color32::from_rgb(255, 220, 80))));
    }

    // 状態表示
    let mut notes = Vec::new();
    if report.waiting {
        notes.push("デコード中…".to_string());
    }
    if report.unsupported_blend {
        notes.push("未対応の合成モードを「通常」で表示しています".to_string());
    }
    notes.extend(report.errors.iter().cloned());
    for (i, n) in notes.iter().enumerate() {
        painter.text(
            screen.left_top() + Vec2::new(8.0, 8.0 + i as f32 * 18.0),
            Align2::LEFT_TOP,
            n,
            FontId::proportional(13.0),
            Color32::from_rgb(255, 200, 120),
        );
    }
}

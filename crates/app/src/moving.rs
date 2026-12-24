//! A picture that moves by itself: it asks for a new frame when one is due and it is on screen,
//! without the rest of the interface being built again.

use crate::Picture;
use iced::advanced::widget::{Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell, image, layout, mouse, renderer};
use iced::widget::image::Handle;
use iced::{Element, Event, Length, Rectangle, Size, window};
use std::time::{Duration, Instant};

pub struct Moving<'a> {
    pub(crate) picture: &'a Picture,
    pub size: Size,
    pub since: Instant,
    pub on: bool,
}

impl<M, T, R: image::Renderer<Handle = Handle>> Widget<M, T, R> for Moving<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size.width), Length::Fixed(self.size.height))
    }

    fn layout(&mut self, _: &mut Tree, _: &R, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, self.size.width, self.size.height)
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &R,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        seen: &Rectangle,
    ) {
        if let Event::Window(window::Event::RedrawRequested(now)) = event
            && self.on
            && self.picture.moves()
            && layout.bounds().intersects(seen)
        {
            let left = self.picture.frame(now.duration_since(self.since)).1;
            // Some GIFs ask for more than anyone can see
            shell.request_redraw_at(*now + left.max(Duration::from_millis(16)));
        }
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut R,
        _: &T,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        seen: &Rectangle,
    ) {
        if let Some(clip) = layout.bounds().intersection(seen) {
            let now = self.picture.frame(self.since.elapsed()).0;
            renderer.draw_image(image::Image::new(now), layout.bounds(), clip);
        }
    }
}

impl<'a, M: 'a, T: 'a, R: image::Renderer<Handle = Handle> + 'a> From<Moving<'a>> for Element<'a, M, T, R> {
    fn from(m: Moving<'a>) -> Self {
        Element::new(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::window::RedrawRequest;

    #[test]
    fn a_new_frame_is_asked_for_only_when_it_will_be_seen() {
        let frame = || Handle::from_rgba(1, 1, vec![0; 4]);
        let moving = Picture {
            frames: vec![(frame(), 100), (frame(), 300)],
            w: 1.,
            h: 1.,
        };
        let still = Picture {
            frames: vec![(frame(), 100)],
            w: 1.,
            h: 1.,
        };
        let since = Instant::now();
        let asks = |picture, on, top: f32| {
            let mut m = Moving {
                picture,
                size: Size::new(10., 10.),
                since,
                on,
            };
            let node = layout::Node::new(m.size);
            let seen = Rectangle::new([0., top].into(), Size::new(50., 50.));
            let event = Event::Window(window::Event::RedrawRequested(since + Duration::from_millis(150)));
            let mut messages: Vec<()> = vec![];
            let mut shell = Shell::new(&mut messages);
            Widget::<(), (), ()>::update(
                &mut m,
                &mut Tree::empty(),
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &(),
                &mut clipboard::Null,
                &mut shell,
                &seen,
            );
            shell.redraw_request()
        };
        assert_eq!(
            asks(&moving, true, 0.),
            RedrawRequest::At(since + Duration::from_millis(300))
        );
        for (picture, on, top) in [(&still, true, 0.), (&moving, false, 0.), (&moving, true, 40.)] {
            assert_eq!(asks(picture, on, top), RedrawRequest::Wait);
        }
    }
}

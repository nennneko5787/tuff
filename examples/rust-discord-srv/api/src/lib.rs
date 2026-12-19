// SPDX-License-Identifier: MIT
//! The Discord plugin's typed notification interface (`tuff-discord:api`),
//! generated from `wit/discord.wit`. Other plugins call
//! `webhook::Webhook::any().notify_embed(...)`; the Discord plugin serves
//! `webhook::Serve`.

#[rustfmt::skip]
#[allow(dead_code)]
mod api;

pub use api::*;

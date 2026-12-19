//! Commands, events, logins, io and timers delivered to plugins.

use super::*;

/// The click a click filter is compared against: the held item and its
/// top-level `custom_data` keys, the clicked block, and who clicked where.
pub(crate) struct ClickQuery {
    pub kind: ClickKind,
    pub item: Option<String>,
    pub tags: Vec<String>,
    pub block: Option<String>,
    pub uuid: u128,
    pub level: tuff_storage::admin::PermissionLevel,
    pub dimension: String,
    pub position: [f64; 3],
}

impl ClickQuery {
    fn matches(&self, shared: &Shared, filter: &ClickFilter) -> bool {
        filter.kind == self.kind
            && filter
                .item
                .as_deref()
                .is_none_or(|wanted| self.item.as_deref() == Some(wanted))
            && filter
                .tag
                .as_deref()
                .is_none_or(|wanted| self.tags.iter().any(|tag| tag == wanted))
            && filter.block.as_deref().is_none_or(|wanted| {
                self.block
                    .as_deref()
                    .is_some_and(|got| crate::portal::same_block(got, wanted))
            })
            && filter.scope.applies_to(
                shared,
                self.uuid,
                self.level,
                &self.dimension,
                self.position,
            )
    }
}

impl Actor {
    pub(super) async fn command(&mut self, player: Player, line: String) -> Option<CommandOutcome> {
        let (owner, line) = self.index.borrow().resolve(&line)?;
        match self
            .call(&owner, move |sandbox| sandbox.command(player, &line))
            .await?
        {
            Ok((result, effects)) => Some(CommandOutcome {
                result,
                replies: self.apply(&owner, effects).await,
            }),
            Err(fault) => {
                self.fail(&owner, "a command", &fault).await;
                Some(CommandOutcome {
                    result: Err(format!("{owner} failed and was unloaded")),
                    replies: Vec::new(),
                })
            }
        }
    }

    pub(super) async fn suggest(&mut self, player: Player, line: String) -> Option<Vec<String>> {
        let (owner, mut resolved) = self.index.borrow().resolve(&line)?;
        if line.ends_with(' ') && !resolved.ends_with(' ') {
            resolved.push(' ');
        }
        let line = resolved;
        match self
            .call(&owner, move |sandbox| sandbox.suggest(player, &line))
            .await?
        {
            Ok(found) => Some(found),
            Err(fault) => {
                self.fail(&owner, "a suggestion", &fault).await;
                None
            }
        }
    }

    pub(super) async fn event(&mut self, event: Event, player: Option<Player>) {
        let kind = sandbox::kind_of(&event);
        let leaving = match &event {
            Event::Leave(left) => Some(sandbox::uuid_of(left.uuid)),
            _ => None,
        };
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(kind))
            .filter(|plugin| match &event {
                Event::ConfigChange(_) => false,
                Event::Payload(message) => plugin.registration.channels.contains(&message.channel),
                Event::InsideBlock(inside) => {
                    let block = inside.state.split('[').next().unwrap_or_default();
                    plugin
                        .registration
                        .watched
                        .iter()
                        .any(|watched| crate::portal::same_block(watched, block))
                }
                _ => true,
            })
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        self.deliver_event(listeners, event, player).await;
        self.forget_left(leaving);
    }

    fn forget_left(&mut self, uuid: Option<u128>) {
        let Some(uuid) = uuid else {
            return;
        };
        for plugin in self.plugins.values_mut() {
            if let Some(sandbox) = plugin.sandbox.as_mut() {
                sandbox.forget_player(uuid);
            }
        }
    }

    pub(super) async fn login(&mut self, player: Player, address: String) -> Option<String> {
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(EventKinds::LOGIN))
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        let event = Arc::new(Event::Login(crate::wit::bindings::types::LoginAttempt {
            player: player.to_wit(),
            address,
        }));
        let mut refusal = None;
        for id in listeners {
            let (who, event) = (player.clone(), event.clone());
            match self
                .call(&id, move |sandbox| sandbox.event(&event, Some(who)))
                .await
            {
                Some(Ok(mut effects)) => {
                    refusal = refusal.or(effects.login_refusal.take());
                    self.apply(&id, effects).await;
                }
                Some(Err(fault)) => self.fail(&id, "a login event", &fault).await,
                None => {}
            }
            if refusal.is_some() {
                break;
            }
        }
        refusal
    }

    /// Asks every plugin listening for this event whether to cancel the
    /// action it reports. Any plugin may cancel; a fault unloads it.
    pub(super) async fn decide_event(&mut self, event: Event, player: Option<Player>) -> bool {
        let kind = sandbox::kind_of(&event);
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(kind))
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        self.decide_with(listeners, event, player).await
    }

    /// Like [`Self::decide_event`], returning an optional replacement damage
    /// set by a `damage-pre` listener alongside whether it cancelled the hit.
    pub(super) async fn decide_damage_event(
        &mut self,
        event: Event,
        player: Option<Player>,
    ) -> (bool, Option<f32>) {
        let kind = sandbox::kind_of(&event);
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(kind))
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        let event = Arc::new(event);
        let mut cancelled = false;
        let mut damage = None;
        for id in listeners {
            let (who, event) = (player.clone(), event.clone());
            match self
                .call(&id, move |sandbox| sandbox.event(&event, who))
                .await
            {
                Some(Ok(effects)) => {
                    if effects.event_damage.is_some() {
                        damage = effects.event_damage;
                    }
                    let stop = effects.event_cancelled;
                    self.apply(&id, effects).await;
                    if stop {
                        cancelled = true;
                        break;
                    }
                }
                Some(Err(fault)) => self.fail(&id, "a cancelable event", &fault).await,
                None => {}
            }
        }
        (cancelled, damage)
    }

    /// Asks the plugins whose click filter matches `query` (and those with
    /// click listeners but no filter of that kind) whether to cancel the
    /// click; the others never hear it.
    pub(super) async fn decide_click(
        &mut self,
        event: Event,
        player: Option<Player>,
        query: ClickQuery,
    ) -> bool {
        let kind = sandbox::kind_of(&event);
        let shared = &self.shared;
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(kind))
            .filter(|plugin| {
                !plugin
                    .registration
                    .clicks
                    .iter()
                    .any(|filter| filter.kind == query.kind)
                    || plugin
                        .registration
                        .clicks
                        .iter()
                        .any(|filter| query.matches(shared, filter))
            })
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        self.decide_with(listeners, event, player).await
    }

    async fn decide_with(
        &mut self,
        listeners: Vec<String>,
        event: Event,
        player: Option<Player>,
    ) -> bool {
        let event = Arc::new(event);
        let leaving = match &*event {
            Event::Leave(left) => Some(sandbox::uuid_of(left.uuid)),
            _ => None,
        };
        for id in listeners {
            let (who, event) = (player.clone(), event.clone());
            match self
                .call(&id, move |sandbox| sandbox.event(&event, who))
                .await
            {
                Some(Ok(effects)) => {
                    let cancelled = effects.event_cancelled;
                    self.apply(&id, effects).await;
                    if cancelled {
                        self.forget_left(leaving);
                        return true;
                    }
                }
                Some(Err(fault)) => self.fail(&id, "a cancelable event", &fault).await,
                None => {}
            }
        }
        self.forget_left(leaving);
        false
    }

    pub(super) fn detailed_event(
        &mut self,
        event: Event,
        player: Option<Player>,
        detail: crate::guard::Detail,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let kind = sandbox::kind_of(&event);
        let listeners: Vec<String> = self
            .plugins
            .values()
            .filter(|plugin| plugin.registration.events.intersects(kind))
            .map(|plugin| plugin.manifest.id.clone())
            .collect();
        self.deliver_event_with(listeners, event, player, Some(Arc::new(detail)))
    }

    pub(super) async fn deliver_event(
        &mut self,
        listeners: Vec<String>,
        event: Event,
        player: Option<Player>,
    ) {
        self.deliver_event_with(listeners, event, player, None)
            .await;
    }

    pub(super) fn deliver_event_with(
        &mut self,
        listeners: Vec<String>,
        event: Event,
        player: Option<Player>,
        detail: Option<Arc<crate::guard::Detail>>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let event = Arc::new(event);
            for id in listeners {
                let (player, event, detail) = (player.clone(), event.clone(), detail.clone());
                match self
                    .call(&id, move |sandbox| {
                        sandbox.event_with(&event, player, detail.as_deref())
                    })
                    .await
                {
                    Some(Ok(effects)) => {
                        self.apply(&id, effects).await;
                    }
                    Some(Err(fault)) => self.fail(&id, "an event", &fault).await,
                    None => {}
                }
            }
        })
    }

    pub(super) async fn deliver_io(&mut self, delivery: crate::net::Delivery) {
        let id = delivery.plugin.clone();
        let current = self
            .plugins
            .get(&id)
            .is_some_and(|plugin| plugin.generation == delivery.generation);
        if !current {
            return;
        }
        match self
            .call(&id, move |sandbox| sandbox.io(&delivery.event))
            .await
        {
            Some(Ok(effects)) => {
                self.apply(&id, effects).await;
            }
            Some(Err(fault)) => self.fail(&id, "an I/O event", &fault).await,
            None => {}
        }
    }

    pub(super) async fn fire_due(&mut self) {
        let now = *self.shared.server_ticks.borrow();
        self.service_traffic(now);
        self.deliver().await;
        if now >= self.flushed_at + FLUSH_TICKS {
            self.flushed_at = now;
            self.flush_all().await;
        }
        while let Some(entry) = self.timers.first_entry() {
            if entry.key().0 > now {
                break;
            }
            let timer = entry.remove();
            let current = self
                .plugins
                .get(&timer.plugin)
                .is_some_and(|plugin| plugin.generation == timer.generation);
            if !current {
                continue;
            }
            let token = timer.token;
            match self
                .call(&timer.plugin, move |sandbox| sandbox.timer(token))
                .await
            {
                Some(Ok(effects)) => {
                    self.apply(&timer.plugin, effects).await;
                }
                Some(Err(fault)) => self.fail(&timer.plugin, "a timer", &fault).await,
                None => {}
            }
            self.deliver().await;
        }
    }
}

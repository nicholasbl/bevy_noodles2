/// Installs the Core extension asset types and native Bevy projections.
pub struct CorePlugin;

impl Plugin for CorePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<N2ExtensionRegistry>();
        app.world_mut()
            .resource_mut::<N2ExtensionRegistry>()
            .register(EXTENSION_CORE);

        // `MeshPlugin` normally owns this initialization. Minimal/headless
        // apps may omit it, while initializing twice would replace Bevy's
        // existing asset storage and duplicate its maintenance systems.
        if !app.world().contains_resource::<Assets<Mesh>>() {
            app.init_asset::<Mesh>();
        }

        app.init_asset::<N2Buffer>()
            .init_asset::<N2Environment>()
            .init_asset::<N2Image>()
            .init_asset::<N2Mesh>()
            .init_asset::<N2PbrMaterial>()
            .init_asset::<N2Animation>()
            .init_asset::<N2AnimSampler>()
            .init_asset::<N2PbrMaterialFeatureSet>()
            .init_resource::<CoreAssets>()
            .init_resource::<BufferDeliverySettings>()
            .init_resource::<BevyMeshPublicationCache>()
            .init_resource::<BevyMaterialPublicationCache>()
            .init_resource::<BevyTexturePublicationCache>()
            .register_n2_component::<N2Name>()
            .register_n2_component::<N2SessionTime>()
            .register_n2_component::<N2ProposalTarget>()
            .register_n2_component::<N2TransformProposal>()
            .register_n2_component::<N2ParameterValueProposal>()
            .register_n2_component::<N2SelectionProposal>()
            .register_n2_component::<N2Transform>()
            .register_n2_component::<N2ChildOf>()
            .register_n2_component::<N2MeshComponent>()
            .register_n2_component::<ReplicatedInstances>()
            .register_n2_projection::<BevyMeshProjection>()
            .register_n2_projection::<ReplicatedMaterialProjection>()
            .register_n2_projection::<BevyMaterialProjection>()
            .register_n2_projection::<InstancedMaterialProjection>()
            .register_n2_projection::<PublishedInstancesProjection>()
            .register_n2_projection::<BevyNameProjection>()
            .register_n2_projection::<BevyTransformProjection>()
            .register_n2_projection::<BevyChildOfProjection>()
            .register_n2_projection::<BevyVisibilityProjection>()
            .register_n2_incoming_asset::<IncomingBufferCodec>()
            .register_n2_incoming_asset::<IncomingMeshCodec>()
            .register_n2_incoming_asset::<IncomingImageCodec>()
            .register_n2_incoming_asset::<IncomingMaterialFeatureSetCodec>()
            .register_n2_incoming_asset::<IncomingMaterialCodec>()
            .register_n2_incoming_component::<IncomingBevyMesh>()
            .register_n2_incoming_component::<IncomingBevyMaterial>()
            .register_n2_incoming_component::<IncomingInstances>()
            .register_n2_incoming_component::<IncomingSessionTime>()
            .register_n2_incoming_component::<IncomingProposalTarget>()
            .register_n2_incoming_component::<IncomingTransformProposal>()
            .register_n2_incoming_component::<IncomingParameterValueProposal>()
            .register_n2_incoming_component::<IncomingSelectionProposal>()
            .register_n2_incoming_component::<IncomingBevyName>()
            .register_n2_incoming_component::<IncomingBevyTransform>()
            .register_n2_incoming_component::<IncomingBevyChildOf>()
            .register_n2_incoming_component::<IncomingBevyVisibility>()
            .add_systems(
                N2Sync,
                (
                    prepare_bevy_meshes,
                    prepare_bevy_materials,
                    prepare_instances,
                )
                    .in_set(N2SyncSet::PrepareAssets),
            )
            .add_systems(PreUpdate, project_replicated_render_components);
        crate::code::install(app);
        crate::rpc::install(app);
        crate::event::install(app);
        crate::parameter::install(app);
        crate::animation::install(app);
        init_render_asset_storage(app);
        text::install(app);
        canvas::install(app);
        registration::install(app);
        if !app.is_plugin_added::<ExplicitInstancesPlugin>() {
            app.add_plugins(ExplicitInstancesPlugin);
        }
    }

    fn finish(&self, app: &mut App) {
        if app.get_sub_app(bevy::render::RenderApp).is_some() {
            canvas::install_renderer(app);
        }
    }
}

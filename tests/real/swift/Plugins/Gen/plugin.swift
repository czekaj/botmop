import PackagePlugin

/// Writes one source file with the prebuilt tool, as a code generator does.
@main
struct Gen: BuildToolPlugin {
    func createBuildCommands(context: PluginContext, target: Target) throws -> [Command] {
        let output = context.pluginWorkDirectory.appending("Generated.swift")
        return [
            .buildCommand(
                displayName: "Generate a source file",
                executable: try context.tool(named: "tool").path,
                arguments: [output.string],
                outputFiles: [output]
            )
        ]
    }
}

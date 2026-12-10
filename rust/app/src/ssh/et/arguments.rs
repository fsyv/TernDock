pub(super) const DEFAULT_PORT: u16 = 2022;

pub(super) fn endpoint_arguments(
    user_host: String,
    port: u16,
    jump: Option<(String, u16)>,
) -> Vec<String> {
    let mut arguments = Vec::with_capacity(7);
    if port != DEFAULT_PORT {
        arguments.extend(["-p".into(), port.to_string()]);
    }
    if let Some((host, port)) = jump {
        arguments.extend([
            "--jumphost".into(),
            host,
            "--jport".into(),
            port.to_string(),
        ]);
    }
    arguments.push(user_host);
    arguments
}

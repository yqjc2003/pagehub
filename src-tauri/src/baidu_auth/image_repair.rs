use super::*;
use crate::image_store::ImageRef;
use std::path::Path;

// Only a definite absence or a successful read with invalid content permits
// repair. Timeouts and permission errors must never trigger replacement.
pub(super) async fn verify<F: std::future::Future<Output = Result<Vec<u8>, String>>>(
    client: &reqwest::Client,
    token: &str,
    api: &str,
    upload: &str,
    dir: Option<&Path>,
    image: &ImageRef,
    old: Option<&CloudFile>,
    fetch: &(impl Fn(CloudFile) -> F + Sync),
) -> Result<(CloudFile, Vec<u8>), String> {
    let reason = match old {
        Some(file) if file.size == image.size as u64 => {
            let bytes = fetch(file.clone()).await?;
            match image.verify(&bytes) {
                Ok(()) => return Ok((file.clone(), bytes)),
                Err(e) => e,
            }
        }
        Some(_) => "图片大小不匹配".to_string(),
        None => "百度网盘中没有此图片".to_string(),
    };
    let dir = dir.ok_or_else(|| reason.clone())?;
    let bytes = image
        .bytes(dir)
        .await
        .map_err(|e| format!("{reason}，没有可用的修复副本：{e}"))?;
    let path = format!("{IMAGE_DIR}/{}", image.hash);
    let nonce = uuid::Uuid::new_v4().simple();
    let temp = format!("{IMAGE_DIR}/repair-{nonce}.tmp");
    let backup = format!("{IMAGE_DIR}/damaged-{}-{nonce}", image.hash);
    let id = upload_bytes(None, client, token, &temp, &bytes, None, api, upload).await?;
    let staged = find_cloud_file_at(client, token, &temp, api)
        .await?
        .filter(|f| f.fs_id == id && f.size == image.size as u64)
        .ok_or("无法确认暂存图片")?;
    image.verify(&fetch(staged.clone()).await?)?;
    // Keep the original under a unique name. Both renames fail on conflict.
    if let Some(original) = old {
        rename_cloud_file_at(client, token, &path, &backup, original, api).await?;
    }
    let file = rename_cloud_file_at(client, token, &temp, &path, &staged, api)
        .await
        .map_err(|e| format!("图片未能确认发布，已保留修复副本，请重试：{e}"))?;
    let data = fetch(file.clone()).await?;
    image.verify(&data)?;
    Ok((file, data))
}

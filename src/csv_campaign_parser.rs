use csv::Reader;
use ethers_rs::{Address, Eip55};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, error::Error};

use crate::utils::csv_validator::{
    validate_csv_header, validate_csv_row, AddressColumnValidator, AddressType, AmountColumnValidator, ColumnValidator,
    ValidationError,
};

/// Maximum number of decimals accepted for campaign amounts. ERC-20 `decimals` is a `uint8`.
pub const MAX_DECIMALS: usize = 255;

/// Record inside a CSV airstream campaign
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CampaignCsvRecord {
    pub address: String,
    pub amount: u128,
}

/// The abstraction of a CSV airstream campaign
pub struct CampaignCsvParsed {
    pub records: Vec<CampaignCsvRecord>,
    pub validation_errors: Vec<ValidationError>,
    pub number_of_recipients: i32,
    pub total_amount: u128,
}

impl CampaignCsvParsed {
    /// Creates a `CampaignCsvParsed` for Ethereum addresses
    pub fn build_ethereum(
        rdr: Reader<&[u8]>,
        decimals: usize,
    ) -> Result<CampaignCsvParsed, Box<dyn Error + Send + Sync>> {
        Self::build(rdr, decimals, AddressType::Ethereum)
    }

    /// Creates a `CampaignCsvParsed`` from reader and the number of decimals for each amount. It performs a validation
    /// against each row of the reader. All the validation errors identified will be stored inside the
    /// `validation_errors` member. Keep in mind that this function uses the validators required for a valid
    /// Airstream campaign.
    ///
    /// # Examples
    ///
    /// ```
    /// use sablier_merkle_api::csv_campaign_parser::CampaignCsvParsed;
    /// use sablier_merkle_api::utils::csv_validator::AddressType;
    /// use csv::ReaderBuilder;
    /// let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,100.0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
    /// let reader = ReaderBuilder::new().from_reader(csv_data.as_bytes());
    /// let result = CampaignCsvParsed::build_ethereum(reader, 2);
    /// assert!(result.is_ok());
    /// let result = result.unwrap();
    /// assert_eq!(result.records.len(), 2);
    /// assert_eq!(result.total_amount, 30000);
    /// assert_eq!(result.number_of_recipients, 2);
    /// assert!(result.validation_errors.is_empty());
    /// ```
    pub fn build(
        rdr: Reader<&[u8]>,
        decimals: usize,
        address_type: AddressType,
    ) -> Result<CampaignCsvParsed, Box<dyn Error + Send + Sync>> {
        let mut rdr = rdr;
        let mut validation_errors = Vec::new();
        let mut records: Vec<CampaignCsvRecord> = Vec::new();
        let mut total_amount: u128 = 0;
        let mut number_of_recipients: i32 = 0;
        // Decimals come from the request, so a pattern that cannot be compiled is reported as a validation error.
        let amount_regex = match build_amount_regex(decimals) {
            Ok(regex) => regex,
            Err(error) => {
                validation_errors.push(ValidationError {
                    row: 1,
                    message: format!("Unable to validate amounts for the provided decimals: {error}"),
                });
                return Ok(CampaignCsvParsed { total_amount, number_of_recipients, records, validation_errors });
            }
        };

        let amount_validator = AmountColumnValidator { regex: amount_regex };
        let address_validator = AddressColumnValidator::new(address_type);

        let validators: Vec<&dyn ColumnValidator> = vec![&address_validator, &amount_validator];
        let mut unique_addresses: HashSet<String> = HashSet::new();

        // Validate the CSV header
        let header_errors = match rdr.headers() {
            Ok(header) => validate_csv_header(header, &validators),
            Err(error) if matches!(error.kind(), csv::ErrorKind::Utf8 { .. }) => {
                Some(ValidationError { row: 1, message: String::from("The CSV header must be valid UTF-8") })
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(error) = header_errors {
            validation_errors.push(error);
            return Ok(CampaignCsvParsed { total_amount, number_of_recipients, records, validation_errors });
        }

        let mut record_count = 0;

        for (row_index, result) in rdr.records().enumerate() {
            record_count += 1;
            let row = row_index + 2;
            if result.is_err() {
                validation_errors.push(ValidationError { row, message: String::from("Invalid row") });
                continue;
            }
            let record = result.unwrap();

            if validation_errors.len() >= 100 {
                break;
            }

            let address_field = record[0].trim();
            let amount_field = record[1].trim();
            let row_errors = validate_csv_row(&record, row_index, &validators);
            if !row_errors.is_empty() {
                validation_errors.extend(row_errors);
            }

            if unique_addresses.contains(&address_field.to_lowercase()) {
                validation_errors.push(ValidationError {
                    row,
                    message: String::from(
                        "Each recipient should have an unique address. This address was already specified in file",
                    ),
                });
            }

            if validation_errors.is_empty() {
                let address = address_field.to_string().to_lowercase();
                let Some(padded_amount) = pad_value(amount_field, decimals) else {
                    validation_errors
                        .push(ValidationError { row, message: String::from("The amount exceeds the supported range") });
                    continue;
                };
                let Some(next_total) = total_amount.checked_add(padded_amount) else {
                    validation_errors.push(ValidationError {
                        row,
                        message: String::from("The total amount exceeds the supported range"),
                    });
                    continue;
                };
                total_amount = next_total;
                number_of_recipients += 1;
                unique_addresses.insert(address.clone());

                let formatted_address = match address_type {
                    AddressType::Ethereum => Address::to_checksum_string(&Address::from_str(&address, false).unwrap()),
                };

                records.push(CampaignCsvRecord { address: formatted_address, amount: padded_amount });
            }
        }

        if record_count <= 1 {
            let error = ValidationError {
                row: 1,
                message: String::from("An airstream campaign must have at least 2 recipients"),
            };
            validation_errors.push(error);
        }
        Ok(CampaignCsvParsed { total_amount, number_of_recipients, records, validation_errors })
    }
}

/// Builds the regex that validates an amount with at most `decimals` decimal places.
fn build_amount_regex(decimals: usize) -> Result<Regex, regex::Error> {
    Regex::new(&format!(r"^[+]?\d*\.?\d{{0,{decimals}}}$"))
}

/// Pad a number with the specified number of decimals
///
/// Returns `None` when the scaled integer cannot be parsed as `u128` or the input has too many decimal places.
///
/// # Examples
///
/// ```
/// use sablier_merkle_api::csv_campaign_parser::pad_value;
///
/// assert_eq!(pad_value("480.5", 3), Some(480500));
/// assert_eq!(pad_value("613", 2), Some(61300));
/// assert_eq!(pad_value("123.", 1), Some(1230));
/// ```
pub fn pad_value(s: &str, no_decimals: usize) -> Option<u128> {
    let decimal_point = s.find('.').unwrap_or(s.len());
    if decimal_point == s.len() {
        return format!("{}{}", s, "0".repeat(no_decimals)).parse().ok();
    }

    let decimals = s.len() - decimal_point - 1;
    let padding = no_decimals.checked_sub(decimals)?;
    let mut result = String::with_capacity(s.len() + padding);
    result.push_str(&s[0..decimal_point]);
    result.push_str(&s[decimal_point + 1..]);

    for _ in 0..padding {
        result.push('0');
    }

    result.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use csv::ReaderBuilder;

    fn create_reader(input: &str) -> Reader<&[u8]> {
        ReaderBuilder::new().from_reader(input.as_bytes())
    }

    #[test]
    fn test_pad_value() {
        assert_eq!(pad_value("480.5", 3), Some(480500));
        assert_eq!(pad_value("613", 2), Some(61300));
        assert_eq!(pad_value("123.", 1), Some(1230));
        assert_eq!(pad_value("+0.5", 18), Some(500_000_000_000_000_000));
        assert_eq!(pad_value("1.23", 1), None);
        assert_eq!(pad_value("340282366920938463463.374607431768211455", 18), Some(u128::MAX));
        assert_eq!(pad_value("340282366920938463463.374607431768211456", 18), None);
    }

    #[test]
    fn test_csv_scaled_amount_overflow() {
        let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,340282366920938463464\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,1";
        let result = CampaignCsvParsed::build_ethereum(create_reader(csv_data), 18).unwrap();

        assert_eq!(result.validation_errors[0].row, 2);
        assert_eq!(result.validation_errors[0].message, "The amount exceeds the supported range");
        assert!(result.records.is_empty());
    }

    #[test]
    fn test_csv_total_amount_overflow() {
        let csv_data = format!(
            "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,{}\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,1",
            u128::MAX
        );
        let result = CampaignCsvParsed::build_ethereum(create_reader(&csv_data), 0).unwrap();

        assert_eq!(result.validation_errors[0].row, 3);
        assert_eq!(result.validation_errors[0].message, "The total amount exceeds the supported range");
        assert_eq!(result.total_amount, u128::MAX);
        assert_eq!(result.records.len(), 1);
    }

    #[test]
    fn test_csv_total_amount_at_limit() {
        let csv_data = format!(
            "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,{}\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,1",
            u128::MAX - 1
        );
        let result = CampaignCsvParsed::build_ethereum(create_reader(&csv_data), 0).unwrap();

        assert!(result.validation_errors.is_empty());
        assert_eq!(result.total_amount, u128::MAX);
        assert_eq!(result.records.len(), 2);
    }

    #[test]
    fn test_max_decimals_builds_and_parses() {
        // The smallest unit with 255 decimals: 0.(254 zeros)1
        let unit = format!("0.{}1", "0".repeat(MAX_DECIMALS - 1));
        let csv_data = format!(
            "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,{unit}\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,{unit}"
        );
        let result = CampaignCsvParsed::build_ethereum(create_reader(&csv_data), MAX_DECIMALS).unwrap();

        assert!(result.validation_errors.is_empty());
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.total_amount, 2);
    }

    #[test]
    fn test_oversized_decimals_pattern_is_a_validation_error() {
        let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,100.0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        for decimals in [usize::from(u16::MAX), usize::MAX] {
            assert!(build_amount_regex(decimals).is_err());
            let result = CampaignCsvParsed::build_ethereum(create_reader(csv_data), decimals).unwrap();

            assert_eq!(result.validation_errors.len(), 1);
            assert_eq!(result.validation_errors[0].row, 1);
            assert!(result.validation_errors[0].message.starts_with("Unable to validate amounts"));
            assert!(result.records.is_empty());
        }
    }

    #[test]
    fn test_non_ascii_input_does_not_panic() {
        let csv_data = "address,amount\n0xİ9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,١٢\n\u{0}\u{ffff},٣";
        let result = CampaignCsvParsed::build_ethereum(create_reader(csv_data), 2).unwrap();

        assert!(!result.validation_errors.is_empty());
    }

    #[test]
    fn test_valid_csv_ethereum() {
        let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,100.0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build_ethereum(reader, 2);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert_eq!(result.records.len(), 2);
        assert_eq!(result.total_amount, 30000);
        assert_eq!(result.number_of_recipients, 2);
        assert!(result.validation_errors.is_empty());
    }

    #[test]
    fn test_csv_wrong_header() {
        let csv_data = "address,amount_invalid\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,100.0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build_ethereum(reader, 2);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(
            result.validation_errors[0].message,
            "CSV header invalid. The csv header should contain `amount` column. The amount column id missing"
        );
    }

    #[test]
    fn test_csv_missing_header() {
        let csv_data =
            "address\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build_ethereum(reader, 2);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Insufficient columns");
    }

    #[test]
    fn test_csv_row_missing_column() {
        let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build_ethereum(reader, 2);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Invalid row");
    }

    #[test]
    fn test_csv_row_invalid_address_ethereum() {
        let csv_data = "address,amount\n0xThisIsNotAnAddress,100.0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build_ethereum(reader, 2);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Invalid Ethereum address");
        assert_eq!(result.validation_errors[0].row, 2);
    }

    #[test]
    fn test_csv_duplicated_addresses() {
        let csv_data = "address,amount\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491,100.0\n0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491, 200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build(reader, 2, AddressType::Ethereum);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(
            result.validation_errors[0].message,
            "Each recipient should have an unique address. This address was already specified in file"
        );
        assert_eq!(result.validation_errors[0].row, 3);
    }

    #[test]
    fn test_csv_row_alphanumeric_amount() {
        let csv_data = "address,amount\n0x0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491, alphanumeric_amount\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build(reader, 2, AddressType::Ethereum);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Amounts should be positive, in normal notation, with an optional decimal point and a maximum number of decimals as provided by the query parameter.");
        assert_eq!(result.validation_errors[0].row, 2);
    }

    #[test]
    fn test_csv_row_amount_0() {
        let csv_data = "address,amount\n0x0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491, 0\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build(reader, 2, AddressType::Ethereum);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "The amount cannot be 0");
        assert_eq!(result.validation_errors[0].row, 2);
    }

    #[test]
    fn test_csv_row_amount_negative() {
        let csv_data = "address,amount\n0x0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491, -1\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build(reader, 2, AddressType::Ethereum);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Amounts should be positive, in normal notation, with an optional decimal point and a maximum number of decimals as provided by the query parameter.");
        assert_eq!(result.validation_errors[0].row, 2);
    }

    #[test]
    fn test_csv_row_amount_wrong_precision() {
        let csv_data = "address,amount\n0x0x9ad7CAD4F10D0c3f875b8a2fd292590490c9f491, 1.1234\n0xf976aF93B0A5A9F55A7f285a3B5355B8575Eb5bc,200.0";
        let reader = create_reader(csv_data);
        let result = CampaignCsvParsed::build(reader, 2, AddressType::Ethereum);
        assert!(result.is_ok());
        let result = result.unwrap();

        assert!(!result.validation_errors.is_empty());
        assert_eq!(result.validation_errors[0].message, "Amounts should be positive, in normal notation, with an optional decimal point and a maximum number of decimals as provided by the query parameter.");
        assert_eq!(result.validation_errors[0].row, 2);
    }
}
